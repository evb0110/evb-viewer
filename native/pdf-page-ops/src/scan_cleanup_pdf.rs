//! Scan cleanup's browser inspection of a PDF: each page's geometry record,
//! with the rasters it paints as `pdfimages -list` reports them and whether
//! it has annotations. Desktop reads the same facts from its page-size
//! sidecar, pdfimages and the annotation index.

use lopdf::{content::Operation, Dictionary, Document, Object, ObjectId, Stream};
use scan_primitives::source_raster::PageGrid;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};

#[cfg(test)]
use crate::page_sizes::dominant_full_page_image;
use crate::page_sizes::{
    dominant_full_page_image_with_limit, object_number, page_size_entry, resolved_dictionary,
    Matrix, PageSizeEntry,
};
use crate::pdf_source::written_real;
#[cfg(test)]
use crate::PageTreeResolver;
use crate::{
    domain_error, reclassify_domain_error, resolve_page_rotation_with_ancestors, resolve_page_view,
    ByteSource, NativeErrorCode, PdfObjectSource, Result, ScanCleanupSourceSession,
    MAX_DECOMPRESSED_PDF_STREAM_BYTES,
};

/// One image a page paints, as `pdfimages -list` reports it: an image or
/// stencil, or the active soft or explicit mask attached to an image, which
/// carries its parent image's object number (zero for an inline image).
/// Resolution is the image's pixels over the placement it is painted at, as
/// the listing prints it and desktop parses it back.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
struct RasterUse {
    kind: &'static str,
    width_px: i64,
    height_px: i64,
    bits_per_component: i64,
    /// Parent image object number (0 for inline images; matches `pdfimages -list`
    /// and the shared mask/background reducer).
    object_number: u32,
    /// Parent image generation number (0 for inline images).
    generation_number: u16,
    /// Actual stream object number (for `smask`/`mask`, the mask stream's own ref;
    /// 0 for inline images or direct/unreferenced streams).
    actual_object_number: u32,
    /// Actual stream generation number.
    actual_generation_number: u16,
    /// Zero-based occurrence ordinal within the page.
    image_ordinal: u32,
    x_ppi: i64,
    y_ppi: i64,
    /// Normalized `/Filter` names in application order (empty when unfiltered).
    filters: Vec<String>,
    /// `pdfimages -list`-compatible encoding label (`jpx`, `jbig2`, `jpeg`, `ccitt`, `image`, `unknown`).
    encoding: &'static str,
    /// `/Decode` polarity: `"default"` (absent or `[0 1]`), `"inverted"` (`[1 0]`), or `"other"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    decode_polarity: Option<&'static str>,
    /// True when `/DecodeParms` specifies a non-null `/JBIG2Globals` stream.
    has_jbig2_globals: bool,
    /// True when a non-null `/DecodeParms` dictionary or array is present.
    has_decode_parms: bool,
    /// Verified raw encoded stream byte length in the source, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_length: Option<u64>,
    /// Current transformation matrix `[a, b, c, d, e, f]` at paint time.
    placement: [f64; 6],
    /// True when painted inside an ExtGState `/SMask` transparency group Form.
    /// Keeps group-internal images distinct from an image's attached `/SMask`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    in_soft_mask_group: bool,
}

const MAX_FORM_XOBJECT_DEPTH: usize = 12;
const MAX_VISITED_FORMS_PER_PAGE: usize = 256;
const MAX_RASTER_USES_PER_PAGE: usize = 4_096;
const MAX_ANNOTATIONS_PER_PAGE: usize = 4_096;
const MAX_GRAPHICS_STATE_DEPTH: usize = 256;
const MAX_MARKED_CONTENT_DEPTH: usize = 256;
const MAX_INSPECT_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OccurrenceColorSpaceScope {
    pub(crate) unestablished: bool,
    pub(crate) remaps_default_gray: bool,
    pub(crate) remaps_default_rgb: bool,
    remaps_default_cmyk: bool,
}

struct RasterInventory {
    uses: Vec<RasterUse>,
    /// Effective color-space scope captured at each `uses[i]` paint site.
    color_space_scopes: Vec<OccurrenceColorSpaceScope>,
    /// False where the page may paint images this walk could not read or
    /// measure, as where pdfimages skips content.
    complete: bool,
    /// First reason `complete` became `false`, when incomplete.
    incomplete_reason: Option<&'static str>,
    /// True when the page paints visible vector text outside every painted image.
    has_visible_text_outside_images: bool,
    /// The placement inventory alone cannot establish painted page coverage.
    coverage_complex: bool,
    has_annotation_rasters: bool,
}

impl RasterInventory {
    fn new() -> Self {
        Self {
            uses: Vec::new(),
            color_space_scopes: Vec::new(),
            complete: true,
            incomplete_reason: None,
            has_visible_text_outside_images: false,
            coverage_complex: false,
            has_annotation_rasters: false,
        }
    }

    fn mark_incomplete(&mut self, reason: &'static str) {
        self.complete = false;
        if self.incomplete_reason.is_none() {
            self.incomplete_reason = Some(reason);
        }
    }
}

/// The names a content stream resolves: its XObjects, marked-content properties,
/// color spaces (for default device color-space remapping), and extended graphics states.
pub(crate) struct ResourceScope<'a> {
    pub(crate) xobjects: HashMap<Vec<u8>, &'a Object>,
    properties: HashMap<Vec<u8>, &'a Object>,
    pub(crate) color_spaces: HashMap<Vec<u8>, &'a Object>,
    color_spaces_unestablished: bool,
    pub(crate) ext_g_states: HashMap<Vec<u8>, &'a Object>,
}

pub(crate) fn resource_scope<'a>(
    document: &'a Document,
    resources: impl Iterator<Item = &'a Dictionary>,
) -> ResourceScope<'a> {
    let mut scope = ResourceScope {
        xobjects: HashMap::new(),
        properties: HashMap::new(),
        color_spaces: HashMap::new(),
        color_spaces_unestablished: false,
        ext_g_states: HashMap::new(),
    };
    for resources in resources {
        if let Ok(raw_cs) = resources.get(b"ColorSpace") {
            let is_null = matches!(document.resolved(raw_cs), Ok(Object::Null));
            if !is_null && resolved_dictionary(document, raw_cs).is_none() {
                scope.color_spaces_unestablished = true;
            }
        }
        for (key, names) in [
            (b"XObject".as_slice(), &mut scope.xobjects),
            (b"Properties".as_slice(), &mut scope.properties),
            (b"ColorSpace".as_slice(), &mut scope.color_spaces),
            (b"ExtGState".as_slice(), &mut scope.ext_g_states),
        ] {
            if let Some(dictionary) = resources
                .get(key)
                .ok()
                .and_then(|object| resolved_dictionary(document, object))
            {
                for (name, object) in dictionary {
                    names.insert(name.clone(), object);
                }
            }
        }
    }
    scope
}

/// Whether `scope` remaps `device_name` through `default_name`
/// (`/DefaultGray`, `/DefaultRGB`, `/DefaultCMYK`) per ISO 32000-1 8.6.5.6.
pub(crate) fn has_default_color_space(
    document: &Document,
    scope: &ResourceScope<'_>,
    default_name: &[u8],
    device_name: &[u8],
) -> bool {
    let Some(&raw) = scope.color_spaces.get(default_name) else {
        return false;
    };
    let Ok(resolved) = document.resolved(raw) else {
        return true;
    };
    match resolved {
        Object::Null => false,
        Object::Name(name) if name.as_slice() == device_name => false,
        Object::Array(values)
            if values.len() == 1
                && document
                    .resolved(&values[0])
                    .ok()
                    .and_then(|object| object.as_name().ok())
                    == Some(device_name) =>
        {
            false
        }
        _ => true,
    }
}

pub(crate) fn occurrence_color_space_scope(
    document: &Document,
    scope: &ResourceScope<'_>,
) -> OccurrenceColorSpaceScope {
    OccurrenceColorSpaceScope {
        unestablished: scope.color_spaces_unestablished,
        remaps_default_gray: has_default_color_space(
            document,
            scope,
            b"DefaultGray",
            b"DeviceGray",
        ),
        remaps_default_rgb: has_default_color_space(document, scope, b"DefaultRGB", b"DeviceRGB"),
        remaps_default_cmyk: has_default_color_space(
            document,
            scope,
            b"DefaultCMYK",
            b"DeviceCMYK",
        ),
    }
}

/// Whether the catalog carries a non-device `/OutputIntents` entry
/// (ISO 32000-1 14.11.5) that may remap device colors during rendering.
pub(crate) fn catalog_has_non_device_output_intent(document: &Document) -> bool {
    let Ok(catalog) = document.catalog() else {
        return false;
    };
    let Ok(raw) = catalog.get(b"OutputIntents") else {
        return false;
    };
    let Ok(resolved) = document.resolved(raw) else {
        return false;
    };
    match resolved {
        Object::Null => false,
        Object::Array(items) => items.iter().any(|item| match document.resolved(item) {
            Ok(Object::Null) | Err(_) => false,
            Ok(Object::Dictionary(dict)) => {
                dict.get(b"DestOutputProfile")
                    .ok()
                    .and_then(|object| document.resolved(object).ok())
                    .is_some_and(|object| !matches!(object, Object::Null))
                    || dict
                        .get(b"DestOutputProfileRef")
                        .ok()
                        .and_then(|object| document.resolved(object).ok())
                        .is_some_and(|object| !matches!(object, Object::Null))
                    || dict.has(b"S")
                    || dict.has(b"OutputConditionIdentifier")
            }
            Ok(_) => true,
        }),
        _ => true,
    }
}

/// The document's default optional-content configuration, which decides
/// whether marked content and XObjects in a layer are painted at all.
struct OptionalContent {
    base_off: bool,
    on: Vec<ObjectId>,
    off: Vec<ObjectId>,
}

impl OptionalContent {
    fn read(document: &Document) -> Self {
        let configuration = document
            .catalog()
            .ok()
            .and_then(|catalog| catalog.get(b"OCProperties").ok())
            .and_then(|object| resolved_dictionary(document, object))
            .and_then(|properties| properties.get(b"D").ok())
            .and_then(|object| resolved_dictionary(document, object));
        let references = |key: &[u8]| {
            configuration
                .and_then(|configuration| configuration.get(key).ok())
                .and_then(|object| document.resolved(object).ok())
                .and_then(|object| object.as_array().ok())
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|value| value.as_reference().ok())
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            base_off: configuration
                .and_then(|configuration| configuration.get(b"BaseState").ok())
                .and_then(|object| object.as_name().ok())
                == Some(b"OFF".as_slice()),
            on: references(b"ON"),
            off: references(b"OFF"),
        }
    }

    fn group_visible(&self, id: ObjectId) -> bool {
        if self.base_off {
            self.on.contains(&id)
        } else {
            !self.off.contains(&id)
        }
    }

    /// Whether an optional-content group or membership dictionary is shown.
    fn visible(
        &self,
        document: &Document,
        object: &Object,
        inventory: &mut RasterInventory,
    ) -> bool {
        let Some(dictionary) = resolved_dictionary(document, object) else {
            return true;
        };
        match dictionary.get(b"Type").and_then(Object::as_name).ok() {
            Some(b"OCG") => object
                .as_reference()
                .map_or(true, |id| self.group_visible(id)),
            Some(b"OCMD") => {
                if dictionary.has(b"VE") {
                    inventory.mark_incomplete("ocmd visibility expression unsupported");
                    return true;
                }
                let groups: Vec<ObjectId> = match dictionary.get(b"OCGs").ok().and_then(|object| {
                    document
                        .resolved(object)
                        .ok()
                        .map(|resolved| (object, resolved))
                }) {
                    Some((_, Object::Array(values))) => values
                        .iter()
                        .filter_map(|value| value.as_reference().ok())
                        .collect(),
                    Some((Object::Reference(id), _)) => vec![*id],
                    _ => return true,
                };
                let shown = groups.iter().map(|id| self.group_visible(*id));
                match dictionary.get(b"P").and_then(Object::as_name).ok() {
                    Some(b"AllOn") => shown.into_iter().all(|on| on),
                    Some(b"AnyOff") => shown.into_iter().any(|on| !on),
                    Some(b"AllOff") => shown.into_iter().all(|on| !on),
                    _ => shown.into_iter().any(|on| on),
                }
            }
            _ => true,
        }
    }
}

pub(crate) fn dictionary_value<'a>(
    document: &'a Document,
    dictionary: &'a Dictionary,
    keys: &[&[u8]],
) -> Option<&'a Object> {
    keys.iter()
        .find_map(|key| dictionary.get(key).ok())
        .and_then(|object| document.resolved(object).ok())
}

/// Resolves an indirect reference chain to its final `ObjectId` (if indirect)
/// and target `&Stream`.
pub(crate) fn resolve_stream_with_id<'a>(
    document: &'a Document,
    mut object: &'a Object,
) -> Option<(Option<ObjectId>, &'a Stream)> {
    let mut last_id = None;
    let mut visited = HashSet::new();
    for _ in 0..128 {
        match object {
            Object::Reference(id) => {
                if !visited.insert(*id) {
                    return None;
                }
                last_id = Some(*id);
                object = document.objects.get(id)?;
            }
            Object::Stream(stream) => return Some((last_id, stream)),
            _ => return None,
        }
    }
    None
}

fn normalize_filter_name(raw: &[u8]) -> String {
    match raw {
        b"AHx" | b"ASCIIHexDecode" => "ASCIIHexDecode".to_string(),
        b"A85" | b"ASCII85Decode" => "ASCII85Decode".to_string(),
        b"LZW" | b"LZWDecode" => "LZWDecode".to_string(),
        b"Fl" | b"FlateDecode" => "FlateDecode".to_string(),
        b"RL" | b"RunLengthDecode" => "RunLengthDecode".to_string(),
        b"CCF" | b"CCITTFaxDecode" => "CCITTFaxDecode".to_string(),
        b"DCT" | b"DCTDecode" => "DCTDecode".to_string(),
        b"JBIG2Decode" => "JBIG2Decode".to_string(),
        b"JPXDecode" => "JPXDecode".to_string(),
        b"Crypt" => "Crypt".to_string(),
        other => String::from_utf8_lossy(other).into_owned(),
    }
}

fn extract_stream_filters(document: &Document, dictionary: &Dictionary) -> Option<Vec<String>> {
    let Some(raw) = dictionary_value(document, dictionary, &[b"Filter", b"F"]) else {
        return Some(Vec::new());
    };
    match raw {
        Object::Null => Some(Vec::new()),
        Object::Name(name) => Some(vec![normalize_filter_name(name)]),
        Object::Array(items) => {
            let mut filters = Vec::with_capacity(items.len());
            for item in items {
                let resolved = document.resolved(item).ok()?;
                let name = resolved.as_name().ok()?;
                filters.push(normalize_filter_name(name));
            }
            Some(filters)
        }
        _ => None,
    }
}

fn encoding_from_filters(filters: &[String]) -> &'static str {
    match filters.last().map(String::as_str) {
        None => "image",
        Some("JPXDecode") => "jpx",
        Some("JBIG2Decode") => "jbig2",
        Some("DCTDecode") => "jpeg",
        Some("CCITTFaxDecode") => "ccitt",
        Some(
            "FlateDecode" | "LZWDecode" | "RunLengthDecode" | "ASCIIHexDecode" | "ASCII85Decode",
        ) => "image",
        Some(_) => "unknown",
    }
}

fn extract_decode_polarity(document: &Document, dictionary: &Dictionary) -> Option<&'static str> {
    let Some(raw) = dictionary_value(document, dictionary, &[b"Decode", b"D"]) else {
        return Some("default");
    };
    if matches!(raw, Object::Null) {
        return Some("default");
    }
    let Ok(array) = raw.as_array() else {
        return Some("other");
    };
    if array.len() != 2 {
        return Some("other");
    }
    let first = document.resolved(&array[0]).ok().and_then(object_number);
    let second = document.resolved(&array[1]).ok().and_then(object_number);
    match (first, second) {
        (Some(a), Some(b)) if a == 0.0 && b == 1.0 => Some("default"),
        (Some(a), Some(b)) if a == 1.0 && b == 0.0 => Some("inverted"),
        _ => Some("other"),
    }
}

pub(crate) fn dict_has_or_unresolved_jbig2_globals(document: &Document, dict: &Dictionary) -> bool {
    match dict.get(b"JBIG2Globals") {
        Err(_) => false,
        Ok(raw) => match document.resolved(raw) {
            Ok(Object::Null) => false,
            Ok(_) | Err(_) => true,
        },
    }
}

/// Inspects the true `JBIG2Decode` stage's `/DecodeParms` (including array and
/// indirect `/DecodeParms` and indirect `/JBIG2Globals`). Returns `true` when
/// `/JBIG2Globals` is present or unresolved on any `JBIG2Decode` stage.
fn jbig2_stage_has_globals(
    document: &Document,
    dictionary: &Dictionary,
    filters: &[String],
) -> bool {
    let jbig2_indices: Vec<usize> = filters
        .iter()
        .enumerate()
        .filter_map(|(idx, name)| (name == "JBIG2Decode").then_some(idx))
        .collect();
    if jbig2_indices.is_empty() {
        return false;
    }
    let Some(raw) = dictionary
        .get(b"DecodeParms")
        .ok()
        .or_else(|| dictionary.get(b"DP").ok())
    else {
        return false;
    };
    let Ok(resolved) = document.resolved(raw) else {
        // Unresolved indirect DecodeParms on a JBIG2 stream cannot prove absence of globals.
        return true;
    };
    match resolved {
        Object::Null => false,
        Object::Dictionary(dict) => {
            if filters.len() == 1 {
                dict_has_or_unresolved_jbig2_globals(document, dict)
            } else {
                // Single DecodeParms dict for a multi-filter pipeline is ambiguous/invalid.
                true
            }
        }
        Object::Array(items) => {
            if items.len() != filters.len() {
                return true;
            }
            for idx in jbig2_indices {
                match document.resolved(&items[idx]) {
                    Ok(Object::Null) => {}
                    Ok(Object::Dictionary(dict)) => {
                        if dict_has_or_unresolved_jbig2_globals(document, dict) {
                            return true;
                        }
                    }
                    _ => return true,
                }
            }
            false
        }
        _ => true,
    }
}

fn inspect_decode_parms(
    document: &Document,
    dictionary: &Dictionary,
    filters: Option<&[String]>,
) -> (bool, bool) {
    let Some(raw) = dictionary
        .get(b"DecodeParms")
        .ok()
        .or_else(|| dictionary.get(b"DP").ok())
    else {
        return (false, false);
    };
    let has_parms = match document.resolved(raw) {
        Ok(Object::Null) => false,
        Ok(Object::Dictionary(_)) => true,
        Ok(Object::Array(items)) => items
            .iter()
            .any(|item| !matches!(document.resolved(item), Ok(Object::Null))),
        Ok(_) | Err(_) => true,
    };
    let has_globals = match filters {
        Some(filters) => jbig2_stage_has_globals(document, dictionary, filters),
        None => has_parms,
    };
    (has_parms, has_globals)
}

/// Pixels over painted points, as pdfimages prints it and desktop parses it
/// back: a whole number rounded half to even, and zero below one.
fn image_ppi(pixels: i64, matrix_x: f64, matrix_y: f64) -> i64 {
    let points = matrix_x.hypot(matrix_y);
    if points <= 0.0 || !points.is_finite() {
        return 0;
    }
    let ppi = pixels as f64 * 72.0 / points;
    if ppi >= 1.0 {
        ppi.round_ties_even() as i64
    } else {
        0
    }
}

#[allow(clippy::too_many_arguments)]
fn push_raster_use(
    document: &Document,
    inventory: &mut RasterInventory,
    kind: &'static str,
    dictionary: &Dictionary,
    bits_per_component: i64,
    parent_id: Option<ObjectId>,
    actual_id: Option<ObjectId>,
    stream_length: Option<u64>,
    matrix: Matrix,
    in_soft_mask_group: bool,
    color_space_scope: OccurrenceColorSpaceScope,
) {
    if inventory.uses.len() >= MAX_RASTER_USES_PER_PAGE {
        inventory.mark_incomplete("per-page raster row limit exceeded");
        return;
    }
    let dimension = |keys: &[&[u8]]| {
        dictionary_value(document, dictionary, keys)
            .and_then(|object| object.as_i64().ok())
            .filter(|value| *value > 0)
    };
    let (Some(width_px), Some(height_px)) =
        (dimension(&[b"Width", b"W"]), dimension(&[b"Height", b"H"]))
    else {
        inventory.mark_incomplete("unreadable image dimensions");
        return;
    };
    let (filters, encoding, filters_valid) = match extract_stream_filters(document, dictionary) {
        Some(filters) => {
            let encoding = encoding_from_filters(&filters);
            (filters, encoding, true)
        }
        None => {
            inventory.mark_incomplete("unreadable image filter");
            (Vec::new(), "unknown", false)
        }
    };
    let decode_polarity = extract_decode_polarity(document, dictionary);
    let (has_decode_parms, has_jbig2_globals) = inspect_decode_parms(
        document,
        dictionary,
        filters_valid.then_some(filters.as_slice()),
    );
    let image_ordinal = u32::try_from(inventory.uses.len()).unwrap_or(u32::MAX);
    inventory.uses.push(RasterUse {
        kind,
        width_px,
        height_px,
        bits_per_component,
        object_number: parent_id.map_or(0, |id| id.0),
        generation_number: parent_id.map_or(0, |id| id.1),
        actual_object_number: actual_id.map_or(0, |id| id.0),
        actual_generation_number: actual_id.map_or(0, |id| id.1),
        image_ordinal,
        x_ppi: image_ppi(width_px, matrix.a, matrix.b),
        y_ppi: image_ppi(height_px, matrix.c, matrix.d),
        filters,
        encoding,
        decode_polarity,
        has_jbig2_globals,
        has_decode_parms,
        stream_length,
        placement: [matrix.a, matrix.b, matrix.c, matrix.d, matrix.e, matrix.f],
        in_soft_mask_group,
    });
    inventory.color_space_scopes.push(color_space_scope);
}

pub(crate) fn has_embedded_opacity(document: &Document, dictionary: &Dictionary) -> bool {
    dictionary_value(document, dictionary, &[b"SMaskInData"])
        .and_then(|value| value.as_i64().ok())
        .is_some_and(|mode| mode != 0)
}

pub(crate) fn image_bits(
    document: &Document,
    dictionary: &Dictionary,
    default_bits: i64,
) -> (bool, i64) {
    let stencil = dictionary_value(document, dictionary, &[b"ImageMask", b"IM"])
        .and_then(|object| object.as_bool().ok())
        .unwrap_or(false);
    let bits = dictionary_value(document, dictionary, &[b"BitsPerComponent", b"BPC"])
        .and_then(|object| object.as_i64().ok())
        .unwrap_or(default_bits);
    (stencil, if stencil { 1 } else { bits })
}

#[allow(clippy::too_many_arguments)]
fn record_image_use(
    document: &Document,
    inventory: &mut RasterInventory,
    stream: &Stream,
    object_id: Option<ObjectId>,
    stream_length_of: &impl Fn(Option<ObjectId>, &Stream) -> Option<u64>,
    matrix: Matrix,
    in_soft_mask_group: bool,
    color_space_scope: OccurrenceColorSpaceScope,
) {
    let dictionary = &stream.dict;
    let (stencil, bits) = image_bits(document, dictionary, 8);
    push_raster_use(
        document,
        inventory,
        if stencil { "stencil" } else { "image" },
        dictionary,
        bits,
        object_id,
        object_id,
        stream_length_of(object_id, stream),
        matrix,
        in_soft_mask_group,
        color_space_scope,
    );
    // A JPX stream with non-zero /SMaskInData embeds its opacity channel
    // inside the JP2 codestream rather than in a PDF /SMask stream.
    if has_embedded_opacity(document, dictionary) {
        inventory.mark_incomplete("embedded jpx smask-in-data");
    }
    // A soft mask takes the place of an explicit one; only the active mask is painted.
    let mask = |key: &[u8]| {
        dictionary
            .get(key)
            .ok()
            .and_then(|object| resolve_stream_with_id(document, object))
    };
    let active = mask(b"SMask")
        .map(|(mask_id, mask_stream)| ("smask", mask_id, mask_stream))
        .or_else(|| mask(b"Mask").map(|(mask_id, mask_stream)| ("mask", mask_id, mask_stream)));
    if let Some((kind, mask_id, mask_stream)) = active {
        let (_, mask_bits) = image_bits(document, &mask_stream.dict, 1);
        push_raster_use(
            document,
            inventory,
            kind,
            &mask_stream.dict,
            mask_bits,
            object_id,
            mask_id,
            stream_length_of(mask_id, mask_stream),
            matrix,
            in_soft_mask_group,
            color_space_scope,
        );
    }
}

fn read_matrix_values(values: &[Object], document: Option<&Document>) -> Option<Matrix> {
    if values.len() != 6 {
        return None;
    }
    let resolved = values
        .iter()
        .map(|value| {
            let value = match document {
                Some(doc) => doc.resolved(value).ok()?,
                None => value,
            };
            object_number(value)
                .filter(|number| number.is_finite())
                .map(written_real)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Matrix {
        a: resolved[0],
        b: resolved[1],
        c: resolved[2],
        d: resolved[3],
        e: resolved[4],
        f: resolved[5],
    })
}

pub(crate) fn read_form_matrix(document: &Document, dictionary: &Dictionary) -> Option<Matrix> {
    let Ok(raw) = dictionary.get(b"Matrix") else {
        return Some(Matrix::IDENTITY);
    };
    let resolved = document.resolved(raw).ok()?;
    if matches!(resolved, Object::Null) {
        return Some(Matrix::IDENTITY);
    }
    read_matrix_values(resolved.as_array().ok()?, Some(document))
}

pub(crate) fn decode_form_stream_with_limit(
    document: &Document,
    stream: &Stream,
    limit: usize,
) -> std::result::Result<Vec<u8>, &'static str> {
    let has_filter = match stream.dict.get(b"Filter") {
        Err(_) => false,
        Ok(raw) => match document.resolved(raw) {
            Ok(Object::Null) => false,
            Ok(Object::Array(items)) if items.is_empty() => false,
            _ => true,
        },
    };
    if !has_filter {
        if stream.content.len() > limit {
            return Err("cumulative content byte budget exceeded");
        }
        return Ok(stream.content.clone());
    }
    match crate::load_policy::decompressed_stream_with_limit_in_document(document, stream, limit) {
        Ok(bytes) => Ok(bytes),
        Err(lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded { .. })) => {
            Err("cumulative content byte budget exceeded")
        }
        Err(_) => Err("unreadable form content stream"),
    }
}

pub(crate) fn read_rect_values(
    document: &Document,
    dictionary: &Dictionary,
    key: &[u8],
) -> Option<[f64; 4]> {
    let array = document
        .resolved(dictionary.get(key).ok()?)
        .ok()?
        .as_array()
        .ok()?;
    if array.len() != 4 {
        return None;
    }
    let resolved = array
        .iter()
        .map(|value| {
            document
                .resolved(value)
                .ok()
                .and_then(object_number)
                .filter(|number| number.is_finite())
                .map(written_real)
        })
        .collect::<Option<Vec<_>>>()?;
    Some([resolved[0], resolved[1], resolved[2], resolved[3]])
}

#[derive(Clone, Copy)]
enum ActiveExtGStateSmask<'a> {
    /// A valid transparency group Form soft mask activated at `activation_ctm`.
    Group {
        activation_id: u64,
        stream: &'a Stream,
        object_id: Option<ObjectId>,
        activation_ctm: Matrix,
    },
    /// A malformed or unsupported ExtGState `/SMask` activation.
    Incomplete {
        activation_id: u64,
        reason: &'static str,
    },
}

#[derive(Clone, Copy)]
struct GraphicsState<'a> {
    matrix: Matrix,
    text_rendering_mode: i64,
    text_leading: f64,
    active_extgstate_smask: Option<ActiveExtGStateSmask<'a>>,
}

struct InventoryWalk<'a, 'r, R, L> {
    document: &'a Document,
    optional_content: OptionalContent,
    form_path: Vec<ObjectId>,
    visited_forms: usize,
    remaining_content_bytes: usize,
    read_stream: &'r R,
    stream_length_of: &'r L,
    next_smask_activation_id: u64,
    realized_smask_activations: HashSet<u64>,
    in_soft_mask_group_depth: usize,
    in_annotation_appearance: bool,
    visible_text_origins: Vec<(f64, f64)>,
    inventory: RasterInventory,
}

impl<'a, 'r, R, L> InventoryWalk<'a, 'r, R, L>
where
    R: Fn(ObjectId, &'a Stream, usize) -> lopdf::Result<Cow<'a, Stream>>,
    L: Fn(Option<ObjectId>, &Stream) -> Option<u64>,
{
    fn next_activation_id(&mut self) -> u64 {
        self.next_smask_activation_id = self.next_smask_activation_id.saturating_add(1);
        self.next_smask_activation_id
    }

    fn realize_extgstate_smask(
        &mut self,
        active: ActiveExtGStateSmask<'a>,
        scope: &ResourceScope<'a>,
    ) -> Result<()> {
        match active {
            ActiveExtGStateSmask::Group {
                activation_id,
                stream,
                object_id,
                activation_ctm,
            } => {
                if !self.realized_smask_activations.insert(activation_id) {
                    return Ok(());
                }
                if let Ok(layer) = stream.dict.get(b"OC") {
                    if !self
                        .optional_content
                        .visible(self.document, layer, &mut self.inventory)
                    {
                        return Ok(());
                    }
                }
                self.in_soft_mask_group_depth += 1;
                let walked = self.walk_form(stream, object_id, activation_ctm, scope);
                self.in_soft_mask_group_depth -= 1;
                walked
            }
            ActiveExtGStateSmask::Incomplete {
                activation_id,
                reason,
            } => {
                if self.realized_smask_activations.insert(activation_id) {
                    self.inventory.mark_incomplete(reason);
                }
                Ok(())
            }
        }
    }

    fn walk(
        &mut self,
        operations: &[Operation],
        inline_images: &[crate::content_parse::TInlineImageFacts],
        scope: &ResourceScope<'a>,
        base: Matrix,
    ) -> Result<()> {
        let mut inline_images = inline_images.iter();
        let document = self.document;
        let base_state = GraphicsState {
            matrix: base,
            text_rendering_mode: 0,
            text_leading: 0.0,
            active_extgstate_smask: None,
        };
        let mut state = base_state;
        let mut text_matrix = Matrix::IDENTITY;
        let mut text_line_matrix = Matrix::IDENTITY;
        let mut stack = Vec::new();
        // Each open marked-content sequence, true where its layer is hidden.
        let mut hidden = Vec::<bool>::new();
        for operation in operations {
            let is_hidden = hidden.last().copied().unwrap_or(false);
            match operation.operator.as_str() {
                "q" => {
                    if stack.len() >= MAX_GRAPHICS_STATE_DEPTH {
                        self.inventory
                            .mark_incomplete("graphics state depth limit exceeded");
                        return Ok(());
                    }
                    stack.push(state);
                }
                "Q" => state = stack.pop().unwrap_or(base_state),
                "cm" => {
                    if let Some(values) = read_matrix_values(&operation.operands, None) {
                        state.matrix = values.concat_onto(state.matrix);
                    }
                }
                "BMC" => {
                    if hidden.len() >= MAX_MARKED_CONTENT_DEPTH {
                        self.inventory
                            .mark_incomplete("marked content depth limit exceeded");
                        return Ok(());
                    }
                    hidden.push(is_hidden);
                }
                "BDC" => {
                    if hidden.len() >= MAX_MARKED_CONTENT_DEPTH {
                        self.inventory
                            .mark_incomplete("marked content depth limit exceeded");
                        return Ok(());
                    }
                    let layer = (operation
                        .operands
                        .first()
                        .and_then(|tag| tag.as_name().ok())
                        == Some(b"OC".as_slice()))
                    .then(|| operation.operands.get(1))
                    .flatten();
                    let shown = match layer {
                        Some(Object::Name(name)) => {
                            scope.properties.get(name).is_none_or(|object| {
                                self.optional_content
                                    .visible(document, object, &mut self.inventory)
                            })
                        }
                        Some(object) => {
                            self.optional_content
                                .visible(document, object, &mut self.inventory)
                        }
                        None => true,
                    };
                    hidden.push(is_hidden || !shown);
                }
                "EMC" => {
                    hidden.pop();
                }
                // The dictionary's declared facts, as pdfimages lists them,
                // whether or not lopdf could decode the image itself.
                "BI" => match inline_images.next() {
                    _ if is_hidden => {}
                    Some(&Some((width, height, bits, stencil))) => {
                        if let Some(active) = state.active_extgstate_smask {
                            self.realize_extgstate_smask(active, scope)?;
                        }
                        if self.inventory.uses.len() >= MAX_RASTER_USES_PER_PAGE {
                            self.inventory
                                .mark_incomplete("per-page raster row limit exceeded");
                        } else {
                            let image_ordinal =
                                u32::try_from(self.inventory.uses.len()).unwrap_or(u32::MAX);
                            self.inventory.uses.push(RasterUse {
                                kind: if stencil { "stencil" } else { "image" },
                                width_px: i64::from(width),
                                height_px: i64::from(height),
                                bits_per_component: i64::from(bits),
                                object_number: 0,
                                generation_number: 0,
                                actual_object_number: 0,
                                actual_generation_number: 0,
                                image_ordinal,
                                x_ppi: image_ppi(i64::from(width), state.matrix.a, state.matrix.b),
                                y_ppi: image_ppi(i64::from(height), state.matrix.c, state.matrix.d),
                                filters: Vec::new(),
                                encoding: "image",
                                decode_polarity: Some("default"),
                                has_jbig2_globals: false,
                                has_decode_parms: false,
                                stream_length: None,
                                placement: [
                                    state.matrix.a,
                                    state.matrix.b,
                                    state.matrix.c,
                                    state.matrix.d,
                                    state.matrix.e,
                                    state.matrix.f,
                                ],
                                in_soft_mask_group: self.in_soft_mask_group_depth > 0,
                            });
                            self.inventory
                                .color_space_scopes
                                .push(occurrence_color_space_scope(document, scope));
                        }
                    }
                    _ => self.inventory.mark_incomplete("inline image parse failed"),
                },
                "gs" if operation.operands.len() == 1 => {
                    let Ok(name) = operation.operands[0].as_name() else {
                        continue;
                    };
                    let Some(&raw_state) = scope.ext_g_states.get(name) else {
                        continue;
                    };
                    let Some(state_dict) = resolved_dictionary(document, raw_state) else {
                        let activation = ActiveExtGStateSmask::Incomplete {
                            activation_id: self.next_activation_id(),
                            reason: "unreadable extgstate dictionary",
                        };
                        state.active_extgstate_smask = Some(activation);
                        if !is_hidden {
                            self.realize_extgstate_smask(activation, scope)?;
                        }
                        continue;
                    };
                    if let Ok(raw_smask) = state_dict.get(b"SMask") {
                        match document.resolved(raw_smask) {
                            // `null` or `/None` clears the active soft mask.
                            Ok(Object::Null) => {
                                state.active_extgstate_smask = None;
                            }
                            Ok(Object::Name(smask_name)) if smask_name.as_slice() == b"None" => {
                                state.active_extgstate_smask = None;
                            }
                            Ok(Object::Dictionary(smask_dict)) => {
                                let subtype_ok = smask_dict
                                    .get(b"S")
                                    .ok()
                                    .and_then(|raw| document.resolved(raw).ok())
                                    .and_then(|obj| obj.as_name().ok())
                                    .is_some_and(|s| matches!(s, b"Alpha" | b"Luminosity"));
                                let group_form = smask_dict
                                    .get(b"G")
                                    .ok()
                                    .and_then(|raw| resolve_stream_with_id(document, raw))
                                    .filter(|(_, stream)| {
                                        stream
                                            .dict
                                            .get(b"Subtype")
                                            .ok()
                                            .and_then(|raw| document.resolved(raw).ok())
                                            .and_then(|obj| obj.as_name().ok())
                                            == Some(b"Form".as_slice())
                                    });
                                let activation = match (subtype_ok, group_form) {
                                    (true, Some((form_id, form_stream))) => {
                                        ActiveExtGStateSmask::Group {
                                            activation_id: self.next_activation_id(),
                                            stream: form_stream,
                                            object_id: form_id,
                                            activation_ctm: state.matrix,
                                        }
                                    }
                                    _ => ActiveExtGStateSmask::Incomplete {
                                        activation_id: self.next_activation_id(),
                                        reason: "extgstate-smask-group",
                                    },
                                };
                                state.active_extgstate_smask = Some(activation);
                                if !is_hidden {
                                    self.realize_extgstate_smask(activation, scope)?;
                                }
                            }
                            _ => {
                                let activation = ActiveExtGStateSmask::Incomplete {
                                    activation_id: self.next_activation_id(),
                                    reason: "extgstate-smask",
                                };
                                state.active_extgstate_smask = Some(activation);
                                if !is_hidden {
                                    self.realize_extgstate_smask(activation, scope)?;
                                }
                            }
                        }
                    }
                }
                _ if is_hidden => {}
                "Do" if operation.operands.len() == 1 => {
                    let Ok(name) = operation.operands[0].as_name() else {
                        continue;
                    };
                    let Some(&object) = scope.xobjects.get(name) else {
                        self.inventory.mark_incomplete("missing xobject resource");
                        continue;
                    };
                    let Some((object_id, stream)) = resolve_stream_with_id(document, object) else {
                        self.inventory.mark_incomplete("unreadable xobject stream");
                        continue;
                    };
                    if let Ok(layer) = stream.dict.get(b"OC") {
                        if !self
                            .optional_content
                            .visible(document, layer, &mut self.inventory)
                        {
                            continue;
                        }
                    }
                    let subtype = match stream.dict.get(b"Subtype") {
                        Ok(raw) => match document.resolved(raw) {
                            Ok(Object::Name(name)) => name.as_slice(),
                            _ => {
                                self.inventory
                                    .mark_incomplete("unresolvable xobject subtype");
                                continue;
                            }
                        },
                        Err(_) => {
                            self.inventory.mark_incomplete("missing xobject subtype");
                            continue;
                        }
                    };
                    if matches!(subtype, b"Image" | b"Form") {
                        if let Some(active) = state.active_extgstate_smask {
                            self.realize_extgstate_smask(active, scope)?;
                        }
                    }
                    match subtype {
                        b"Image" => record_image_use(
                            document,
                            &mut self.inventory,
                            stream,
                            object_id,
                            self.stream_length_of,
                            state.matrix,
                            self.in_soft_mask_group_depth > 0,
                            occurrence_color_space_scope(document, scope),
                        ),
                        b"Form" => self.walk_form(stream, object_id, state.matrix, scope)?,
                        b"PS" => {}
                        _ => self.inventory.mark_incomplete("unknown xobject subtype"),
                    }
                }
                "BT" => {
                    text_matrix = Matrix::IDENTITY;
                    text_line_matrix = Matrix::IDENTITY;
                }
                "Tm" => {
                    if let Some(values) = read_matrix_values(&operation.operands, None) {
                        text_matrix = values;
                        text_line_matrix = values;
                    }
                }
                "Td" | "TD" if operation.operands.len() == 2 => {
                    if let (Some(tx), Some(ty)) = (
                        object_number(&operation.operands[0]),
                        object_number(&operation.operands[1]),
                    ) {
                        if tx.is_finite() && ty.is_finite() {
                            if operation.operator == "TD" {
                                state.text_leading = -ty;
                            }
                            let shift = Matrix {
                                a: 1.0,
                                b: 0.0,
                                c: 0.0,
                                d: 1.0,
                                e: tx,
                                f: ty,
                            };
                            text_line_matrix = shift.concat_onto(text_line_matrix);
                            text_matrix = text_line_matrix;
                        }
                    }
                }
                "TL" if operation.operands.len() == 1 => {
                    if let Some(leading) =
                        object_number(&operation.operands[0]).filter(|v| v.is_finite())
                    {
                        state.text_leading = leading;
                    }
                }
                "T*" => {
                    let shift = Matrix {
                        a: 1.0,
                        b: 0.0,
                        c: 0.0,
                        d: 1.0,
                        e: 0.0,
                        f: -state.text_leading,
                    };
                    text_line_matrix = shift.concat_onto(text_line_matrix);
                    text_matrix = text_line_matrix;
                }
                "W" | "W*" if !is_hidden => self.inventory.coverage_complex = true,
                "Tr" if operation.operands.len() == 1 => {
                    if let Ok(mode) = operation.operands[0].as_i64() {
                        state.text_rendering_mode = mode;
                        if !is_hidden && (4..=7).contains(&mode) {
                            self.inventory.coverage_complex = true;
                        }
                    }
                }
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "sh" => {
                    if let Some(active) = state.active_extgstate_smask {
                        self.realize_extgstate_smask(active, scope)?;
                    }
                }
                "Tj" | "TJ" | "'" | "\"" => {
                    if matches!(operation.operator.as_str(), "'" | "\"") {
                        let shift = Matrix {
                            a: 1.0,
                            b: 0.0,
                            c: 0.0,
                            d: 1.0,
                            e: 0.0,
                            f: -state.text_leading,
                        };
                        text_line_matrix = shift.concat_onto(text_line_matrix);
                        text_matrix = text_line_matrix;
                    }
                    if let Some(active) = state.active_extgstate_smask {
                        self.realize_extgstate_smask(active, scope)?;
                    }
                    if !self.in_annotation_appearance
                        && self.in_soft_mask_group_depth == 0
                        && !matches!(state.text_rendering_mode, 3 | 7)
                        && text_op_has_glyphs(&operation.operator, &operation.operands)
                    {
                        let (x, y) = state.matrix.transform(text_matrix.e, text_matrix.f);
                        if x.is_finite() && y.is_finite() {
                            self.visible_text_origins.push((x, y));
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn walk_form(
        &mut self,
        stream: &'a lopdf::Stream,
        object_id: Option<ObjectId>,
        outer: Matrix,
        parent_scope: &ResourceScope<'a>,
    ) -> Result<()> {
        self.inventory.coverage_complex = true;
        // A cycle is a repeat along the current path, not a form painted
        // twice: both uses of a repeated form are real images.
        if object_id.is_some_and(|id| self.form_path.contains(&id))
            || self.form_path.len() >= MAX_FORM_XOBJECT_DEPTH
        {
            self.inventory
                .mark_incomplete("form depth or cycle limit exceeded");
            return Ok(());
        }
        if self.visited_forms >= MAX_VISITED_FORMS_PER_PAGE {
            self.inventory
                .mark_incomplete("visited form limit exceeded");
            return Ok(());
        }
        self.visited_forms += 1;
        let document = self.document;
        let Some(form_matrix) = read_form_matrix(document, &stream.dict) else {
            self.inventory.mark_incomplete("unreadable form matrix");
            return Ok(());
        };
        let own_scope = match stream.dict.get(b"Resources") {
            Ok(object) => match document.resolved(object) {
                Ok(Object::Null) => None,
                Ok(Object::Dictionary(resources)) => {
                    Some(resource_scope(document, std::iter::once(resources)))
                }
                _ => {
                    self.inventory.mark_incomplete("unreadable form resources");
                    None
                }
            },
            Err(_) => None,
        };
        let limit = self.remaining_content_bytes;
        if limit == 0 {
            self.inventory
                .mark_incomplete("cumulative content byte budget exceeded");
            return Ok(());
        }
        let loaded = match object_id {
            Some(id) => match (self.read_stream)(id, stream, limit) {
                Ok(loaded) => loaded,
                Err(_) => {
                    self.inventory
                        .mark_incomplete("unreadable form content stream");
                    return Ok(());
                }
            },
            None => Cow::Borrowed(stream),
        };
        let bytes = match decode_form_stream_with_limit(document, &loaded, limit) {
            Ok(bytes) => bytes,
            Err(reason) => {
                self.inventory.mark_incomplete(reason);
                return Ok(());
            }
        };
        self.remaining_content_bytes = self.remaining_content_bytes.saturating_sub(bytes.len());
        let Ok((Ok(content), inline_images)) =
            crate::content_parse::parse_content_with_inline_images(&bytes)
        else {
            self.inventory
                .mark_incomplete("unparseable form content stream");
            return Ok(());
        };
        self.form_path.extend(object_id);
        let walked = self.walk(
            &content.operations,
            &inline_images,
            own_scope.as_ref().unwrap_or(parent_scope),
            form_matrix.concat_onto(outer),
        );
        if object_id.is_some() {
            self.form_path.pop();
        }
        walked
    }

    /// The images a page's visible annotation appearances paint, placed as
    /// a viewer places them: the appearance box mapped onto the annotation's rectangle.
    fn walk_annotations(
        &mut self,
        page: &'a Dictionary,
        page_scope: &ResourceScope<'a>,
    ) -> Result<()> {
        const HIDDEN: i64 = 2;
        const NO_VIEW: i64 = 32;
        let document = self.document;
        let annotations = crate::page_annotation_array(document, page)?;
        if annotations.len() > MAX_ANNOTATIONS_PER_PAGE {
            self.inventory.mark_incomplete("annotation limit exceeded");
        }
        for annotation in annotations.iter().take(MAX_ANNOTATIONS_PER_PAGE) {
            let Some(annotation) = resolved_dictionary(document, annotation) else {
                continue;
            };
            let flags = annotation.get(b"F").and_then(Object::as_i64).unwrap_or(0);
            if flags & (HIDDEN | NO_VIEW) != 0 {
                continue;
            }
            if let Ok(layer) = annotation.get(b"OC") {
                if !self
                    .optional_content
                    .visible(document, layer, &mut self.inventory)
                {
                    continue;
                }
            }
            let Some(normal) = annotation
                .get(b"AP")
                .ok()
                .and_then(|object| resolved_dictionary(document, object))
                .and_then(|appearances| appearances.get(b"N").ok())
            else {
                continue;
            };
            // A normal appearance is a form, or one form per appearance state.
            let appearance = match document.resolved(normal).ok() {
                Some(Object::Stream(_)) => normal,
                Some(Object::Dictionary(states)) => {
                    // Without a state, viewers such as Poppler show the Off appearance.
                    let state = annotation
                        .get(b"AS")
                        .and_then(Object::as_name)
                        .unwrap_or(b"Off");
                    let Ok(appearance) = states.get(state) else {
                        continue;
                    };
                    appearance
                }
                _ => continue,
            };
            let Some((object_id, stream)) = resolve_stream_with_id(document, appearance) else {
                continue;
            };
            if let Ok(layer) = stream.dict.get(b"OC") {
                if !self
                    .optional_content
                    .visible(document, layer, &mut self.inventory)
                {
                    continue;
                }
            }
            let rect = read_rect_values(document, annotation, b"Rect");
            let bbox = read_rect_values(document, &stream.dict, b"BBox");
            let form_matrix = read_form_matrix(document, &stream.dict);
            let (Some(rect), Some(bbox), Some(form_matrix)) = (rect, bbox, form_matrix) else {
                self.inventory
                    .mark_incomplete("unsupported annotation appearance");
                continue;
            };
            let corners = [
                form_matrix.transform(bbox[0], bbox[1]),
                form_matrix.transform(bbox[2], bbox[1]),
                form_matrix.transform(bbox[0], bbox[3]),
                form_matrix.transform(bbox[2], bbox[3]),
            ];
            let (min_x, max_x, min_y, max_y) = corners.iter().fold(
                (
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                ),
                |(min_x, max_x, min_y, max_y), (x, y)| {
                    (min_x.min(*x), max_x.max(*x), min_y.min(*y), max_y.max(*y))
                },
            );
            let (rect_x, rect_y) = (rect[0].min(rect[2]), rect[1].min(rect[3]));
            let (rect_width, rect_height) = ((rect[2] - rect[0]).abs(), (rect[3] - rect[1]).abs());
            if max_x <= min_x || max_y <= min_y {
                continue;
            }
            let scale_x = rect_width / (max_x - min_x);
            let scale_y = rect_height / (max_y - min_y);
            let placement = Matrix {
                a: scale_x,
                b: 0.0,
                c: 0.0,
                d: scale_y,
                e: rect_x - scale_x * min_x,
                f: rect_y - scale_y * min_y,
            };
            self.walk_form(stream, object_id, placement, page_scope)?;
        }
        Ok(())
    }
}

#[cfg(test)]
fn borrowed_inventory_stream<'d>(
    _: ObjectId,
    stream: &'d Stream,
    _: usize,
) -> lopdf::Result<Cow<'d, Stream>> {
    Ok(Cow::Borrowed(stream))
}

fn in_memory_stream_length(_: Option<ObjectId>, stream: &Stream) -> Option<u64> {
    if !stream.content.is_empty() {
        return Some(stream.content.len() as u64);
    }
    stream
        .dict
        .get(b"Length")
        .and_then(Object::as_i64)
        .ok()
        .and_then(|value| u64::try_from(value).ok())
}

fn page_raster_inventory_read<'d>(
    document: &'d Document,
    page_id: ObjectId,
    max_decompressed_bytes: usize,
    read_stream: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
    stream_length_of: impl Fn(Option<ObjectId>, &Stream) -> Option<u64>,
) -> Result<RasterInventory> {
    let (direct_resources, resource_ids) = document
        .get_page_resources(page_id)
        .map_err(|error| reclassify_domain_error(error.into(), NativeErrorCode::CorruptXref))?;
    // Inherited resources are the fallback; nearer page resources override them.
    let inherited = resource_ids
        .into_iter()
        .rev()
        .filter_map(|id| document.get_dictionary(id).ok());
    let scope = resource_scope(document, inherited.chain(direct_resources));
    let mut walk = InventoryWalk {
        document,
        optional_content: OptionalContent::read(document),
        form_path: Vec::new(),
        visited_forms: 0,
        remaining_content_bytes: max_decompressed_bytes,
        read_stream: &read_stream,
        stream_length_of: &stream_length_of,
        next_smask_activation_id: 0,
        realized_smask_activations: HashSet::new(),
        in_soft_mask_group_depth: 0,
        in_annotation_appearance: false,
        visible_text_origins: Vec::new(),
        inventory: RasterInventory::new(),
    };
    match crate::page_content_read_with_limit(
        document,
        page_id,
        walk.remaining_content_bytes,
        &read_stream,
    ) {
        Ok(bytes) => {
            walk.remaining_content_bytes = walk.remaining_content_bytes.saturating_sub(bytes.len());
            match crate::content_parse::parse_content_with_inline_images(&bytes) {
                Ok((Ok(content), images)) => {
                    walk.walk(&content.operations, &images, &scope, Matrix::IDENTITY)?
                }
                _ => walk
                    .inventory
                    .mark_incomplete("unparseable page content stream"),
            }
        }
        Err(_) => walk.inventory.mark_incomplete("unreadable page content"),
    }
    if !walk.visible_text_origins.is_empty() {
        let image_rects: Vec<crate::PdfRect> = walk
            .inventory
            .uses
            .iter()
            .filter(|u| u.kind == "image" && !u.in_soft_mask_group)
            .filter_map(|u| placement_bounds(u.placement))
            .collect();
        walk.inventory.has_visible_text_outside_images =
            walk.visible_text_origins.iter().any(|&(x, y)| {
                !image_rects
                    .iter()
                    .any(|r| x >= r.x1 && x <= r.x2 && y >= r.y1 && y <= r.y2)
            });
    }
    if let Ok(page) = document.get_dictionary(page_id) {
        let page_rasters = walk.inventory.uses.len();
        walk.in_annotation_appearance = true;
        walk.walk_annotations(page, &scope)?;
        walk.in_annotation_appearance = false;
        walk.inventory.has_annotation_rasters = walk.inventory.uses.len() != page_rasters;
    }
    Ok(walk.inventory)
}

fn text_op_has_glyphs(operator: &str, operands: &[Object]) -> bool {
    let string_has_bytes =
        |obj: &Object| matches!(obj, Object::String(bytes, _) if !bytes.is_empty());
    match operator {
        "Tj" | "'" => operands.last().is_some_and(string_has_bytes),
        "\"" => operands.get(2).is_some_and(string_has_bytes),
        "TJ" => operands
            .first()
            .and_then(|obj| obj.as_array().ok())
            .is_some_and(|items| items.iter().any(string_has_bytes)),
        _ => false,
    }
}

pub(crate) fn placement_bounds([a, b, c, d, e, f]: [f64; 6]) -> Option<crate::PdfRect> {
    let corners = [
        (e, f),
        (a + e, b + f),
        (c + e, d + f),
        (a + c + e, b + d + f),
    ];
    if !corners.iter().all(|(x, y)| x.is_finite() && y.is_finite()) {
        return None;
    }
    let x1 = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let x2 = corners
        .iter()
        .map(|p| p.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let y1 = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let y2 = corners
        .iter()
        .map(|p| p.1)
        .fold(f64::NEG_INFINITY, f64::max);
    (x2 > x1 && y2 > y1).then_some(crate::PdfRect { x1, y1, x2, y2 })
}

#[cfg(test)]
fn page_raster_inventory(
    document: &Document,
    page_id: ObjectId,
    max_decompressed_bytes: usize,
) -> Result<RasterInventory> {
    page_raster_inventory_read(
        document,
        page_id,
        max_decompressed_bytes,
        borrowed_inventory_stream,
        in_memory_stream_length,
    )
}

fn page_has_annotations(document: &Document, page_id: ObjectId) -> Result<bool> {
    Ok(!crate::page_annotation_array(document, document.get_dictionary(page_id)?)?.is_empty())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectedPage {
    #[serde(flatten)]
    entry: PageSizeEntry,
    raster_uses: Vec<RasterUse>,
    raster_inventory_complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    raster_inventory_incomplete_reason: Option<&'static str>,
    has_annotations: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    has_visible_text_outside_images: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectedPages {
    page_count: u32,
    pages: Vec<InspectedPage>,
}

fn encode_inspected_pages(inspected: &InspectedPages) -> Result<Vec<u8>> {
    let encoded = serde_json::to_vec(inspected)?;
    if encoded.len() > MAX_INSPECT_RESPONSE_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "Scan cleanup inspection response exceeds the {MAX_INSPECT_RESPONSE_BYTES}-byte ceiling"
            ),
        ));
    }
    Ok(encoded)
}

/// Scan cleanup's page facts for the browser, which has no sidecar file: the
/// requested pages' records exactly as `write_page_sizes_sidecar_document` writes them,
/// under the document's page count. No requested pages lists every page.
#[cfg(test)]
pub(crate) fn inspect_scan_cleanup_pdf_bytes(data: &[u8], page_numbers: &[u32]) -> Result<Vec<u8>> {
    let document = crate::load_browser_pdf(data)?;
    let resolver = PageTreeResolver::new(&document)?;
    let entry = |page_number: u32, page_id: ObjectId, ancestors: Option<&[ObjectId]>| {
        let page_view = resolve_page_view(&document, page_id)?;
        let rotation = resolve_page_rotation_with_ancestors(&document, page_id, ancestors)?;
        let poppler_rotation = crate::resolve_poppler_page_rotation(&document, page_id, ancestors);
        let dominant_image = dominant_full_page_image(&document, page_id, page_view)?;
        let inventory = page_raster_inventory_read(
            &document,
            page_id,
            MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            borrowed_inventory_stream,
            in_memory_stream_length,
        )?;
        Ok::<_, Box<dyn std::error::Error>>(InspectedPage {
            entry: page_size_entry(
                &document,
                page_number,
                page_id,
                rotation,
                poppler_rotation,
                page_view,
                dominant_image,
            )?,
            raster_uses: inventory.uses,
            raster_inventory_complete: inventory.complete,
            raster_inventory_incomplete_reason: inventory.incomplete_reason,
            has_annotations: page_has_annotations(&document, page_id)?,
            has_visible_text_outside_images: inventory.has_visible_text_outside_images,
        })
    };
    let mut pages = Vec::new();
    if page_numbers.is_empty() {
        resolver.for_each_page_id_with_ancestors_and_count(&document, |page_id, ancestors| {
            let page_number =
                u32::try_from(pages.len() + 1).map_err(|_| "Page-size page number overflow")?;
            pages.push(entry(page_number, page_id, Some(ancestors))?);
            Ok(())
        })?;
    } else {
        for &page_number in page_numbers {
            let (page_id, ancestors) = resolver.page_id_with_ancestors(&document, page_number)?;
            pages.push(entry(page_number, page_id, ancestors.as_deref())?);
        }
    }
    encode_inspected_pages(&InspectedPages {
        page_count: resolver.page_count(),
        pages,
    })
}

/// Range-backed I1 scan-cleanup inspection over a reusable `ScanCleanupSourceSession`.
/// Reads targeted page content, Forms, visible annotation appearances, resources,
/// and `OCProperties` without reading image sample streams.
pub(crate) fn inspect_scan_cleanup_pdf_session<S: ByteSource>(
    session: &mut ScanCleanupSourceSession<S>,
    page_numbers: &[u32],
) -> Result<Vec<u8>> {
    let resolved = session.ensure_pages_loaded(page_numbers)?;
    let page_count = session.page_count();
    let source = session.source();
    let document = &source.document;
    let mut pages = Vec::with_capacity(resolved.len());
    for (page_number, page_id, ancestors) in resolved {
        let ancestors_ref = ancestors.as_deref();
        let page_view = resolve_page_view(source, page_id)?;
        let rotation = resolve_page_rotation_with_ancestors(source, page_id, ancestors_ref)?;
        let poppler_rotation = crate::resolve_poppler_page_rotation(source, page_id, ancestors_ref);
        let dominant_image = dominant_full_page_image_with_limit(
            document,
            page_id,
            page_view,
            MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            |id, stream, max_bytes| source.with_bytes(id, stream, max_bytes),
        )
        .ok()
        .flatten();
        let inventory = page_raster_inventory_read(
            document,
            page_id,
            MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            |id, stream, max_bytes| source.with_bytes(id, stream, max_bytes),
            |id, stream| {
                id.and_then(|object_id| source.stream_range(object_id).map(|(_, _, len)| len))
                    .or_else(|| in_memory_stream_length(id, stream))
            },
        )?;
        pages.push(InspectedPage {
            entry: page_size_entry(
                source,
                page_number,
                page_id,
                rotation,
                poppler_rotation,
                page_view,
                dominant_image,
            )?,
            raster_uses: inventory.uses,
            raster_inventory_complete: inventory.complete,
            raster_inventory_incomplete_reason: inventory.incomplete_reason,
            has_annotations: page_has_annotations(document, page_id)?,
            has_visible_text_outside_images: inventory.has_visible_text_outside_images,
        });
    }
    encode_inspected_pages(&InspectedPages { page_count, pages })
}

/// Range-backed I1 scan-cleanup inspection for a clamped 1-based inclusive page
/// range `first_page..=last_page`. When `first_page > page_count`, returns an
/// empty `pages` array with the document's `page_count`.
pub(crate) fn inspect_scan_cleanup_pdf_range_session<S: ByteSource>(
    session: &mut ScanCleanupSourceSession<S>,
    first_page: u32,
    last_page: u32,
) -> Result<Vec<u8>> {
    if first_page == 0 || last_page < first_page {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Invalid scan cleanup inspection page range",
        ));
    }
    let page_count = session.page_count();
    if first_page > page_count {
        return encode_inspected_pages(&InspectedPages {
            page_count,
            pages: Vec::new(),
        });
    }
    let clamped_last = last_page.min(page_count);
    let page_numbers: Vec<u32> = (first_page..=clamped_last).collect();
    inspect_scan_cleanup_pdf_session(session, &page_numbers)
}

/// One image or mask a page paints, as the source-DPI query measures it.
pub(crate) struct SourceDpiRasterUse {
    pub(crate) kind: &'static str,
    pub(crate) width_px: i64,
    pub(crate) height_px: i64,
    pub(crate) bits_per_component: i64,
    pub(crate) placement: [f64; 6],
    pub(crate) in_soft_mask_group: bool,
    /// The JPEG 2000 stream that carries the real bit depth of this image.
    pub(crate) jpx: Option<ObjectId>,
}

/// A page's raster inventory for the source-DPI query.
pub(crate) struct SourceDpiPageInspection {
    pub(crate) user_unit: f64,
    pub(crate) raster_uses: Vec<SourceDpiRasterUse>,
    pub(crate) raster_inventory_complete: bool,
    pub(crate) coverage_complex: bool,
    pub(crate) single_external_image: bool,
}

fn single_external_image(inventory: &RasterInventory) -> bool {
    !inventory.has_annotation_rasters
        && matches!(inventory.uses.as_slice(), [r]
            if r.kind == "image" && r.object_number != 0 && !r.in_soft_mask_group)
}

/// Walks one already loaded page with the same raster inventory scan cleanup
/// inspection uses, without reading image samples.
pub(crate) fn inspect_page_for_source_dpi<S: ByteSource>(
    source: &crate::SourcePdf<S>,
    page_id: ObjectId,
) -> Result<SourceDpiPageInspection> {
    let user_unit = crate::resolve_page_user_unit(source, page_id)?;
    let inventory = page_raster_inventory_read(
        &source.document,
        page_id,
        MAX_DECOMPRESSED_PDF_STREAM_BYTES,
        |id, stream, max_bytes| source.with_bytes(id, stream, max_bytes),
        |id, stream| {
            id.and_then(|object_id| source.stream_range(object_id).map(|(_, _, len)| len))
                .or_else(|| in_memory_stream_length(id, stream))
        },
    )?;
    // The existing clipped-coverage reader omits inline/annotation images,
    // masks and unsuitable raster sizes, and caps multi-image coverage. Only
    // one ordinary external image can prove a clipped thumbnail without
    // mistaking an omitted scan or a tiled page for mixed content.
    let single_external_image = single_external_image(&inventory);
    Ok(SourceDpiPageInspection {
        user_unit,
        coverage_complex: inventory.coverage_complex,
        single_external_image,
        raster_uses: inventory
            .uses
            .into_iter()
            .map(|use_row| SourceDpiRasterUse {
                kind: use_row.kind,
                width_px: use_row.width_px,
                height_px: use_row.height_px,
                bits_per_component: use_row.bits_per_component,
                placement: use_row.placement,
                in_soft_mask_group: use_row.in_soft_mask_group,
                jpx: (use_row.actual_object_number != 0
                    && use_row
                        .filters
                        .last()
                        .is_some_and(|f| f.as_str() == "JPXDecode"))
                .then_some((
                    use_row.actual_object_number,
                    use_row.actual_generation_number,
                )),
            })
            .collect(),
        raster_inventory_complete: inventory.complete,
    })
}

/// Range-backed I1 scan-cleanup inspection over a one-shot `ByteSource`.
pub(crate) fn inspect_scan_cleanup_pdf_source<S: ByteSource>(
    source: S,
    len: u64,
    page_numbers: &[u32],
) -> Result<Vec<u8>> {
    let mut session = ScanCleanupSourceSession::open(source, len)?;
    inspect_scan_cleanup_pdf_session(&mut session, page_numbers)
}

#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MrcLayerRole {
    Background,
    Foreground,
    SelectionMask,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MrcExpectedFilter {
    #[serde(rename = "JPXDecode")]
    JpxDecode,
    #[serde(rename = "JBIG2Decode")]
    Jbig2Decode,
}

impl MrcExpectedFilter {
    const fn as_str(self) -> &'static str {
        match self {
            Self::JpxDecode => "JPXDecode",
            Self::Jbig2Decode => "JBIG2Decode",
        }
    }
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MrcDecodePolarity {
    Default,
    Inverted,
}

impl MrcDecodePolarity {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Inverted => "inverted",
        }
    }
}

/// Validated descriptor for I2 raw selected MRC stream extraction.
/// Identifies a selected stream object on an immutable source PDF; never carries
/// any source or sink filesystem pathname.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExtractMrcLayerRequest {
    pub(crate) page_number: u32,
    pub(crate) role: MrcLayerRole,
    pub(crate) object_number: u32,
    pub(crate) generation_number: u16,
    pub(crate) expected_filter: MrcExpectedFilter,
    pub(crate) expected_width_px: i64,
    pub(crate) expected_height_px: i64,
    pub(crate) expected_bits_per_component: i64,
    pub(crate) expected_stream_length: u64,
    #[serde(default)]
    pub(crate) parent_object_number: Option<u32>,
    #[serde(default)]
    pub(crate) parent_generation_number: Option<u16>,
    #[serde(default)]
    pub(crate) expected_decode_polarity: Option<MrcDecodePolarity>,
    #[serde(default)]
    pub(crate) expected_placement: Option<[f64; 6]>,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExtractMrcLayerReport {
    pub(crate) page_number: u32,
    pub(crate) role: MrcLayerRole,
    pub(crate) object_number: u32,
    pub(crate) generation_number: u16,
    pub(crate) filter: &'static str,
    pub(crate) width_px: i64,
    pub(crate) height_px: i64,
    pub(crate) bits_per_component: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) decode_polarity: Option<&'static str>,
    pub(crate) byte_length: u64,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(crate) enum ExtractMrcLayerOutcome {
    #[serde(rename = "extracted")]
    Extracted(ExtractMrcLayerReport),
    #[serde(rename = "unsupported")]
    Unsupported { reason: &'static str },
}

/// I2 raw selected MRC stream extraction: validates the inspected selection
/// (page, role, ref/gen, straight JPX/JBIG2 filter, active `/SMask` parent
/// relationship, `/Decode` polarity, absence of `/JBIG2Globals`, dimensions,
/// optional CTM placement, and exact byte length) against immutable `source`,
/// then copies only that verified byte range to `output` in bounded chunks.
/// When `/JBIG2Globals` is present or unresolved on the true JBIG2 stage,
/// returns `Unsupported { reason: "jbig2-globals" }` and writes 0 bytes.
pub(crate) fn extract_mrc_layer_from_source<S: ByteSource>(
    source: S,
    len: u64,
    request_json: &[u8],
    output: &mut impl Write,
) -> Result<ExtractMrcLayerOutcome> {
    let request: ExtractMrcLayerRequest =
        crate::parse_json_sidecar_bytes(request_json, "MRC layer extraction request")?;
    if request.page_number == 0
        || request.object_number == 0
        || request.expected_width_px <= 0
        || request.expected_height_px <= 0
        || request.expected_bits_per_component <= 0
        || request.expected_stream_length == 0
    {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "MRC layer extraction request carries invalid dimensions, object number, or length",
        ));
    }
    match request.role {
        MrcLayerRole::Background | MrcLayerRole::Foreground => {
            if request.expected_filter != MrcExpectedFilter::JpxDecode {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "MRC foreground and background raw extraction admits only JPXDecode",
                ));
            }
            if request.parent_object_number.is_some() || request.parent_generation_number.is_some()
            {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "MRC foreground and background requests must not specify a mask parent",
                ));
            }
        }
        MrcLayerRole::SelectionMask => {
            if request.expected_filter != MrcExpectedFilter::Jbig2Decode {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "MRC selection mask raw extraction admits only JBIG2Decode",
                ));
            }
            if request.expected_bits_per_component != 1 {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "MRC selection mask must be 1 bit per component",
                ));
            }
            if request.parent_object_number.is_none_or(|n| n == 0) {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "MRC selection mask extraction requires its parent foreground object reference",
                ));
            }
        }
    }

    let mut session = ScanCleanupSourceSession::open(source, len)?;
    let resolved = session.ensure_pages_loaded(&[request.page_number])?;
    let &(_, page_id, _) = resolved.first().ok_or_else(|| {
        domain_error(
            NativeErrorCode::InvalidRequest,
            "Requested MRC extraction page was not found",
        )
    })?;

    let pdf = session.source();
    let document = &pdf.document;
    let inventory = page_raster_inventory_read(
        document,
        page_id,
        MAX_DECOMPRESSED_PDF_STREAM_BYTES,
        |id, stream, max_bytes| pdf.with_bytes(id, stream, max_bytes),
        |id, stream| {
            id.and_then(|object_id| {
                pdf.stream_range(object_id)
                    .map(|(_, _, range_len)| range_len)
            })
            .or_else(|| in_memory_stream_length(id, stream))
        },
    )?;
    if !inventory.complete {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            format!(
                "Page {} raster inventory is incomplete ({}); refusing raw MRC extraction",
                request.page_number,
                inventory.incomplete_reason.unwrap_or("unknown")
            ),
        ));
    }

    let expected_kind = match request.role {
        MrcLayerRole::Background | MrcLayerRole::Foreground => "image",
        MrcLayerRole::SelectionMask => "smask",
    };
    let expected_parent_obj = match request.role {
        MrcLayerRole::SelectionMask => request.parent_object_number.unwrap_or(0),
        MrcLayerRole::Background | MrcLayerRole::Foreground => request.object_number,
    };
    let expected_parent_gen = match request.role {
        MrcLayerRole::SelectionMask => request.parent_generation_number.unwrap_or(0),
        MrcLayerRole::Background | MrcLayerRole::Foreground => request.generation_number,
    };
    let placement_matches = |actual: [f64; 6], expected: [f64; 6]| {
        actual
            .iter()
            .zip(expected.iter())
            .all(|(a, b)| a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-3)
    };

    let matching: Vec<&RasterUse> = inventory
        .uses
        .iter()
        .filter(|use_row| {
            !use_row.in_soft_mask_group
                && use_row.kind == expected_kind
                && use_row.actual_object_number == request.object_number
                && use_row.actual_generation_number == request.generation_number
                && use_row.object_number == expected_parent_obj
                && use_row.generation_number == expected_parent_gen
                && use_row.width_px == request.expected_width_px
                && use_row.height_px == request.expected_height_px
                && use_row.bits_per_component == request.expected_bits_per_component
                && request
                    .expected_placement
                    .is_none_or(|expected| placement_matches(use_row.placement, expected))
        })
        .collect();
    if matching.is_empty() {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Selected MRC stream does not match a verified painted occurrence on the requested page",
        ));
    }
    // Reject ambiguous streams whose painted occurrences conflict in role or metadata.
    let same_actual_uses: Vec<&RasterUse> = inventory
        .uses
        .iter()
        .filter(|use_row| {
            use_row.actual_object_number == request.object_number
                && use_row.actual_generation_number == request.generation_number
        })
        .collect();
    if same_actual_uses.iter().any(|use_row| {
        use_row.in_soft_mask_group
            || use_row.kind != expected_kind
            || use_row.object_number != expected_parent_obj
            || use_row.generation_number != expected_parent_gen
    }) {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Selected MRC stream has ambiguous roles or parent associations on the requested page",
        ));
    }

    let actual_id: ObjectId = (request.object_number, request.generation_number);
    let stream = document
        .objects
        .get(&actual_id)
        .and_then(|object| object.as_stream().ok())
        .ok_or_else(|| {
            domain_error(
                NativeErrorCode::InvalidRequest,
                "Selected MRC object is not an indirect PDF stream",
            )
        })?;

    let expected_filter_name = request.expected_filter.as_str();
    let filters = extract_stream_filters(document, &stream.dict).ok_or_else(|| {
        domain_error(
            NativeErrorCode::InvalidRequest,
            "Selected MRC stream has unreadable /Filter",
        )
    })?;
    if request.role == MrcLayerRole::SelectionMask
        && jbig2_stage_has_globals(document, &stream.dict, &filters)
    {
        return Ok(ExtractMrcLayerOutcome::Unsupported {
            reason: "jbig2-globals",
        });
    }
    if filters.len() != 1 || filters[0] != expected_filter_name {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            format!(
                "Selected MRC stream requires straight {expected_filter_name} filter without transport wrappers"
            ),
        ));
    }

    let decode_polarity = match request.role {
        MrcLayerRole::SelectionMask => {
            let parent_id: ObjectId = (expected_parent_obj, expected_parent_gen);
            let parent_stream = document
                .objects
                .get(&parent_id)
                .and_then(|object| object.as_stream().ok())
                .ok_or_else(|| {
                    domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Parent foreground image stream for MRC selection mask was not found",
                    )
                })?;
            let active_smask_id = parent_stream
                .dict
                .get(b"SMask")
                .ok()
                .and_then(|object| resolve_stream_with_id(document, object))
                .and_then(|(id, _)| id);
            if active_smask_id != Some(actual_id) {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Selected MRC mask is not the direct /SMask of its parent foreground image",
                ));
            }
            let polarity = match extract_decode_polarity(document, &stream.dict) {
                Some("default") => "default",
                Some("inverted") => "inverted",
                _ => {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Selected MRC selection mask carries an unsupported /Decode array",
                    ));
                }
            };
            if let Some(expected_polarity) = request.expected_decode_polarity {
                if expected_polarity.as_str() != polarity {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Selected MRC selection mask /Decode polarity does not match descriptor",
                    ));
                }
            }
            Some(polarity)
        }
        MrcLayerRole::Background | MrcLayerRole::Foreground => {
            if has_embedded_opacity(document, &stream.dict) {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Selected JPX MRC stream embeds /SMaskInData and is not admitted for raw copy",
                ));
            }
            None
        }
    };

    let (_, _, range_len) = pdf.stream_range(actual_id).ok_or_else(|| {
        domain_error(
            NativeErrorCode::InvalidRequest,
            "Selected MRC stream has no verifiable source byte range",
        )
    })?;
    if range_len != request.expected_stream_length {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            format!(
                "Selected MRC stream length {range_len} does not match expected {}",
                request.expected_stream_length
            ),
        ));
    }

    let copied = pdf.copy_stream_range(actual_id, output)?;
    if copied != request.expected_stream_length {
        return Err(domain_error(
            NativeErrorCode::Io,
            "Copied MRC stream byte count did not match expected stream length",
        ));
    }

    Ok(ExtractMrcLayerOutcome::Extracted(ExtractMrcLayerReport {
        page_number: request.page_number,
        role: request.role,
        object_number: request.object_number,
        generation_number: request.generation_number,
        filter: expected_filter_name,
        width_px: request.expected_width_px,
        height_px: request.expected_height_px,
        bits_per_component: request.expected_bits_per_component,
        decode_polarity,
        byte_length: copied,
    }))
}

/// How closely a page's source raster matches desktop's: `Exact` when every
/// image decodes to the samples Poppler decodes, `Near` when a JPEG or JPEG
/// 2000 image went through a decoder not proven sample-identical: native
/// builds' Rust decoders, or a variant the browser's C decoders leave to them.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SampleCompatibility {
    Exact,
    Near,
}

/// A request for one page's scan source raster, as desktop's renderer asks
/// `pdftoppm` for it.
#[derive(serde::Deserialize, Debug, Clone, Copy)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ScanRasterRequest {
    pub(crate) page_number: u32,
    pub(crate) dpi: f64,
    /// Fit the page's longer side to this many pixels instead of `dpi`, as `-scale-to` does.
    #[serde(default)]
    pub(crate) scale_to: Option<u32>,
    pub(crate) render_box: ScanRasterBox,
    #[serde(default)]
    pub(crate) include_annotations: bool,
    /// OCR must not resample source pixels with the scan cleanup filter.
    #[serde(default)]
    pub(crate) native_samples_only: bool,
    /// Cleanup can copy an aligned scan instead of scaling it to Poppler's
    /// inclusive image bounds. Other painting programs keep the usual filter.
    #[serde(default)]
    pub(crate) prefer_native_samples: bool,
    #[serde(default)]
    pub(crate) slice: Option<ScanRasterSlice>,
    pub(crate) max_pixels: u64,
    /// Optional pixel ceiling for embedded source images when downscaling a
    /// high-DPI scan or MRC stencil onto a smaller output grid (e.g. 400 DPI
    /// stencil rendered at 150 DPI for analysis). Defaults to `max_pixels`.
    #[serde(default)]
    pub(crate) max_source_image_pixels: Option<u64>,
}

#[derive(serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ScanRasterBox {
    CropBox,
    MediaBox,
    /// The visible crop intersection with browser viewport rounding and physical DPI.
    Viewport,
}

#[derive(serde::Deserialize, Debug, Clone, Copy)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScanRasterSlice {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// The page raster (RGB, top-down rows) or why this page is drawn by the
/// general renderer instead.
#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(crate) enum ScanRaster {
    Raster {
        width: usize,
        height: usize,
        rgb: Vec<u8>,
        compatibility: SampleCompatibility,
    },
    Unsupported(&'static str),
}

struct ScanRasterGrid {
    output: PageGrid,
    // Native-sample eligibility belongs to the entire page, even for a probe
    // or preview slice. A small slice can fit inside a partial image.
    native_page: Option<PageGrid>,
}

fn scan_raster_grid(
    source: &impl PdfObjectSource,
    page_id: ObjectId,
    ancestors: Option<&[ObjectId]>,
    request: ScanRasterRequest,
) -> Result<std::result::Result<ScanRasterGrid, &'static str>> {
    use scan_primitives::source_raster::{
        page_grid, PageBox, Resolution, Slice, SourceRasterError,
    };

    let unit = crate::resolve_page_user_unit(source, page_id)?;
    let resolution = if request.render_box == ScanRasterBox::Viewport {
        if request.scale_to.is_some() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "viewport requires physical DPI",
            ));
        }
        Resolution::ViewportScale((request.dpi / 72.0) * unit)
    } else {
        if unit != 1.0 {
            return Ok(Err("page user unit is not one"));
        }
        request
            .scale_to
            .map_or(Resolution::Dpi(request.dpi), Resolution::ScaleTo)
    };
    let rect = match request.render_box {
        ScanRasterBox::CropBox | ScanRasterBox::Viewport => resolve_page_view(source, page_id)?,
        ScanRasterBox::MediaBox => crate::resolve_inherited_box(source, page_id, b"MediaBox")?,
    };
    let rotation =
        resolve_page_rotation_with_ancestors(source, page_id, ancestors)?.rem_euclid(360);
    let page = PageBox {
        rect: [rect.x1, rect.y1, rect.x2, rect.y2].map(written_real),
        rotation: rotation as u16,
    };
    let slice = request.slice.map(|slice| Slice {
        x: slice.x,
        y: slice.y,
        width: slice.width,
        height: slice.height,
    });
    let grid = match page_grid(page, resolution, slice) {
        Ok(grid) => grid,
        Err(SourceRasterError::Unsupported(reason)) => return Ok(Err(reason)),
        Err(SourceRasterError::TooLarge(message)) => {
            return Err(domain_error(NativeErrorCode::TooLarge, message))
        }
        Err(error) => {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                error.to_string(),
            ))
        }
    };
    if grid
        .width
        .checked_mul(grid.height)
        .is_none_or(|pixels| pixels as u64 > request.max_pixels)
    {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "page raster exceeds its pixel budget",
        ));
    }
    let native_page = if request.prefer_native_samples && !request.native_samples_only {
        Some(if slice.is_some() {
            page_grid(page, resolution, None)?
        } else {
            grid
        })
    } else {
        None
    };
    Ok(Ok(ScanRasterGrid {
        output: grid,
        native_page,
    }))
}

/// The raster of a scanned page, with native samples when requested and
/// aligned, otherwise the scan kernel's Poppler-compatible filtering.
#[cfg(test)]
pub(crate) fn render_scan_cleanup_raster(
    document: &Document,
    request: ScanRasterRequest,
) -> Result<ScanRaster> {
    use scan_primitives::source_raster::{rasterize, SourceRasterError};

    let resolver = PageTreeResolver::new(document)?;
    let page_id = resolver.page_id(document, request.page_number)?;
    if (request.include_annotations
        || request.native_samples_only
        || request.render_box == ScanRasterBox::Viewport)
        && page_has_annotations(document, page_id)?
    {
        return Ok(ScanRaster::Unsupported("page has annotations to draw"));
    }
    let grid = match scan_raster_grid(document, page_id, None, request)? {
        Ok(grid) => grid,
        Err(reason) => return Ok(ScanRaster::Unsupported(reason)),
    };
    let max_pixels = usize::try_from(request.max_pixels).unwrap_or(usize::MAX);
    let program = match scan_paint_program_read(
        document,
        page_id,
        &grid,
        request,
        borrowed_inventory_stream,
    )? {
        Ok(program) => program,
        Err(reason) => return Ok(ScanRaster::Unsupported(reason)),
    };
    let grid = grid.output;
    match rasterize(&grid, &program.paints, max_pixels) {
        Ok(rgb) => Ok(ScanRaster::Raster {
            width: grid.width,
            height: grid.height,
            rgb,
            compatibility: program.compatibility,
        }),
        Err(SourceRasterError::Unsupported(reason)) => Ok(ScanRaster::Unsupported(reason)),
        Err(error) => Err(error.to_string().into()),
    }
}

/// Discriminated report for Operation 48 (`renderScanCleanupRasterFile`):
/// either a verified P6 PPM streamed to the host sink, or why this page must
/// fall back to the general raster host.
#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(crate) enum RenderScanCleanupRasterFileReport {
    #[serde(rename = "rendered", rename_all = "camelCase")]
    Rendered {
        format: &'static str,
        width: usize,
        height: usize,
        compatibility: SampleCompatibility,
        byte_length: u64,
    },
    #[serde(rename = "unsupported", rename_all = "camelCase")]
    Unsupported {
        unsupported: &'static str,
        reason: &'static str,
    },
}

/// Operation 48 over a reusable `ScanCleanupSourceSession`: reads only the
/// requested page's objects and painted image streams by range and streams P6
/// binary PPM rows directly into `output` in bounded chunks.
pub(crate) fn render_scan_cleanup_raster_session<S: ByteSource>(
    session: &mut ScanCleanupSourceSession<S>,
    request_json: &[u8],
    output: &mut impl Write,
) -> Result<RenderScanCleanupRasterFileReport> {
    use scan_primitives::source_raster::{Raster, SourceRasterError};

    let request: ScanRasterRequest =
        crate::parse_json_sidecar_bytes(request_json, "scan raster request")?;
    let resolved = session.ensure_pages_loaded(&[request.page_number])?;
    let &(_, page_id, ref ancestors) = resolved.first().ok_or_else(|| {
        domain_error(
            NativeErrorCode::InvalidRequest,
            "Requested scan raster page was not found",
        )
    })?;
    let pdf = session.source();
    let document = &pdf.document;
    if (request.include_annotations
        || request.native_samples_only
        || request.render_box == ScanRasterBox::Viewport)
        && page_has_annotations(document, page_id)?
    {
        return Ok(RenderScanCleanupRasterFileReport::Unsupported {
            unsupported: "page has annotations to draw",
            reason: "page has annotations to draw",
        });
    }
    let grid = match scan_raster_grid(pdf, page_id, ancestors.as_deref(), request)? {
        Ok(grid) => grid,
        Err(reason) => {
            return Ok(RenderScanCleanupRasterFileReport::Unsupported {
                unsupported: reason,
                reason,
            })
        }
    };
    let max_pixels = usize::try_from(request.max_pixels).unwrap_or(usize::MAX);
    let program = match scan_paint_program_read(
        document,
        page_id,
        &grid,
        request,
        |id, stream, max_bytes| pdf.with_bytes(id, stream, max_bytes),
    )? {
        Ok(program) => program,
        Err(reason) => {
            return Ok(RenderScanCleanupRasterFileReport::Unsupported {
                unsupported: reason,
                reason,
            });
        }
    };
    let grid = grid.output;
    let raster = match Raster::prepare(&grid, &program.paints, max_pixels) {
        Ok(raster) => raster,
        Err(SourceRasterError::Unsupported(reason)) => {
            return Ok(RenderScanCleanupRasterFileReport::Unsupported {
                unsupported: reason,
                reason,
            });
        }
        Err(SourceRasterError::TooLarge(message)) => {
            return Err(domain_error(NativeErrorCode::TooLarge, message));
        }
        Err(error) => return Err(error.to_string().into()),
    };
    let header = format!("P6\n{} {}\n255\n", grid.width, grid.height);
    let byte_length = (grid.width as u64)
        .checked_mul(grid.height as u64)
        .and_then(|pixels| pixels.checked_mul(3))
        .and_then(|rgb| rgb.checked_add(header.len() as u64))
        .ok_or_else(|| domain_error(NativeErrorCode::TooLarge, "P6 output length overflow"))?;
    let mut writer = std::io::BufWriter::with_capacity(1 << 20, output);
    writer
        .write_all(header.as_bytes())
        .map_err(crate::io_domain_error)?;
    raster.write_rows(|rows| writer.write_all(rows).map_err(crate::io_domain_error))?;
    writer.flush().map_err(crate::io_domain_error)?;
    Ok(RenderScanCleanupRasterFileReport::Rendered {
        format: "ppm",
        width: grid.width,
        height: grid.height,
        compatibility: program.compatibility,
        byte_length,
    })
}

/// One-shot range-backed Operation 48 entry point.
#[cfg(test)]
pub(crate) fn render_scan_cleanup_raster_source<S: ByteSource>(
    source: S,
    len: u64,
    request_json: &[u8],
    output: &mut impl Write,
) -> Result<RenderScanCleanupRasterFileReport> {
    let mut session = ScanCleanupSourceSession::open(source, len)?;
    render_scan_cleanup_raster_session(&mut session, request_json, output)
}

struct ScanPaintProgram {
    paints: Vec<scan_primitives::source_raster::Paint>,
    compatibility: SampleCompatibility,
}

/// A stencil's nonstroking fill color together with the device space it came
/// from, so `/DefaultGray` and `/DefaultRGB` can be checked at paint time.
#[derive(Clone, Copy)]
enum FillColor {
    Gray([u8; 3]),
    Rgb([u8; 3]),
}

/// The graphics state the scan program tracks.
#[derive(Default)]
struct PaintState {
    ctm: Matrix,
    fill: Option<FillColor>,
    text_render_mode: i64,
}

impl Default for Matrix {
    fn default() -> Self {
        Matrix::IDENTITY
    }
}

/// The page's painting program in the kernel's terms, or the first reason it
/// is not one. Unknown paints (vectors, visible text, shadings) are allowed
/// only when a later normal opaque image covers the whole bitmap.
fn scan_paint_program_read<'d>(
    document: &'d Document,
    page_id: ObjectId,
    grids: &ScanRasterGrid,
    request: ScanRasterRequest,
    read_stream: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
) -> Result<std::result::Result<ScanPaintProgram, &'static str>> {
    use scan_primitives::source_raster::Paint;

    let grid = &grids.output;
    if catalog_has_non_device_output_intent(document) {
        return Ok(Err("document has output intents"));
    }
    let (direct_resources, resource_ids) = document
        .get_page_resources(page_id)
        .map_err(|error| reclassify_domain_error(error.into(), NativeErrorCode::CorruptXref))?;
    let inherited = resource_ids
        .into_iter()
        .rev()
        .filter_map(|id| document.get_dictionary(id).ok());
    let resources: Vec<&Dictionary> = inherited.chain(direct_resources).collect();
    let scope = resource_scope(document, resources.iter().copied());
    let states = ext_g_states(document, &resources);
    let content_bytes = crate::page_content_read_with_limit(
        document,
        page_id,
        MAX_DECOMPRESSED_PDF_STREAM_BYTES,
        &read_stream,
    )?;
    let (content, inline_images) =
        match crate::content_parse::parse_complete_content_with_inline_images(&content_bytes) {
            Ok((Ok(content), inline_images)) => (content, inline_images),
            _ => return Ok(Err("unparseable page content stream")),
        };
    if !inline_images.is_empty() {
        return Ok(Err("page paints inline images"));
    }
    let mut paints: Vec<Paint> = Vec::new();
    let mut unknown_paint = false;
    let mut compatibility = SampleCompatibility::Exact;
    let mut state = PaintState::default();
    let mut stack: Vec<PaintState> = Vec::new();
    // A path is independent of the graphics-state stack. Only discard a
    // complete `re W n` or `re W* n` sequence when the rectangle cannot clip the page.
    let mut path_empty = true;
    let mut ops = content.operations.iter();
    while let Some(operation) = ops.next() {
        let operands = &operation.operands;
        match operation.operator.as_str() {
            "q" => stack.push(PaintState { ..state }),
            "Q" => match stack.pop() {
                Some(saved) => state = saved,
                None => return Ok(Err("graphics state restore without save")),
            },
            "cm" => {
                let Some(matrix) = read_matrix_values(operands, None) else {
                    return Ok(Err("unreadable transform"));
                };
                state.ctm = matrix.concat_onto(state.ctm);
            }
            "g" => state.fill = gray_fill(operands).map(FillColor::Gray),
            "rg" => state.fill = rgb_fill(operands).map(FillColor::Rgb),
            // Any other fill color space leaves a stencil's fill unknown.
            "cs" | "sc" | "scn" | "k" => state.fill = None,
            "gs" => {
                let Some(name) = operands.first().and_then(|operand| operand.as_name().ok()) else {
                    return Ok(Err("unreadable graphics state"));
                };
                match states.get(name) {
                    Some(dictionary) if normal_opaque_state(document, dictionary) => {}
                    _ => return Ok(Err("graphics state is not normal opaque painting")),
                }
            }
            "re" if path_empty
                && matches!(ops.as_slice(), [clip, end, ..]
                    if matches!(clip.operator.as_str(), "W" | "W*") && end.operator == "n")
                && rect_covers_page(operands, state.ctm, grid.page_rect) =>
            {
                ops.nth(1);
            }
            "m" | "l" | "c" | "v" | "y" | "h" | "re" => path_empty = false,
            "n" => path_empty = true,
            "W" | "W*" => return Ok(Err("page clips")),
            "Tr" => {
                state.text_render_mode = operands
                    .first()
                    .and_then(|mode| mode.as_i64().ok())
                    .unwrap_or(-1);
                if (4..=7).contains(&state.text_render_mode) {
                    return Ok(Err("text clips"));
                }
            }
            "Tj" | "TJ" | "'" | "\"" if state.text_render_mode != 3 => unknown_paint = true,
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                path_empty = true;
                unknown_paint = true;
            }
            "sh" => unknown_paint = true,
            "BDC"
                if operands.first().and_then(|tag| tag.as_name().ok())
                    == Some(b"OC".as_slice()) =>
            {
                return Ok(Err("page uses optional content"));
            }
            "BX" | "EX" | "d0" | "d1" => return Ok(Err("page uses an unsupported operator")),
            "Do" => {
                let Some(name) = operands.first().and_then(|operand| operand.as_name().ok()) else {
                    return Ok(Err("unreadable XObject name"));
                };
                let Some(&object) = scope.xobjects.get(name) else {
                    return Ok(Err("XObject is not in the page resources"));
                };
                let Some((object_id, stream)) = resolve_stream_with_id(document, object) else {
                    return Ok(Err("XObject is not a stream"));
                };
                if stream
                    .dict
                    .get(b"Subtype")
                    .ok()
                    .and_then(|raw| document.resolved(raw).ok())
                    .and_then(|obj| obj.as_name().ok())
                    != Some(b"Image".as_slice())
                {
                    return Ok(Err("page draws a form or other XObject"));
                }
                if stream.dict.has(b"OC") {
                    return Ok(Err("page uses optional content"));
                }
                let placement = [
                    state.ctm.a,
                    state.ctm.b,
                    state.ctm.c,
                    state.ctm.d,
                    state.ctm.e,
                    state.ctm.f,
                ];
                let native_window = if request.native_samples_only {
                    if unknown_paint
                        || !paints.is_empty()
                        || stream.dict.has(b"SMask")
                        || image_bits(document, &stream.dict, 8).0
                    {
                        return Ok(Err("OCR requires a single opaque image"));
                    }
                    // Decoding JPEG and JPEG 2000 can change pixels even at 1:1.
                    if !image_filters(document, &stream.dict).is_some_and(|filters| {
                        filters.iter().all(|filter| {
                            canonical_transport_filter(filter).is_some()
                                || matches!(*filter, b"CCITTFaxDecode" | b"CCF")
                        })
                    }) {
                        return Ok(Err("OCR requires lossless image samples"));
                    }
                    let Some((width, height)) = image_dimensions(document, &stream.dict) else {
                        return Ok(Err("OCR image has no dimensions"));
                    };
                    let Some(window) = grid.native_window(placement, width, height) else {
                        return Ok(Err("OCR image requires resampling"));
                    };
                    Some(window)
                } else {
                    None
                };
                let source_image_max_pixels = request
                    .max_source_image_pixels
                    .unwrap_or(request.max_pixels);
                let paint = match image_paint_read(
                    document,
                    stream,
                    object_id,
                    &scope,
                    placement,
                    state.fill,
                    source_image_max_pixels,
                    &mut compatibility,
                    &read_stream,
                )? {
                    Ok(paint) => paint,
                    Err(reason) => return Ok(Err(reason)),
                };
                if let Some((x, y)) = native_window {
                    let Paint::Image {
                        image,
                        soft_mask: None,
                        ..
                    } = paint
                    else {
                        return Ok(Err("OCR requires a single opaque image"));
                    };
                    paints.push(Paint::NativeImage { image, x, y });
                    continue;
                }
                // A normal opaque image covering the whole bitmap hides everything before it.
                if let Paint::Image {
                    soft_mask: None, ..
                } = paint
                {
                    if covers_bitmap(grid, placement) {
                        paints.clear();
                        unknown_paint = false;
                    }
                }
                paints.push(paint);
            }
            _ => {}
        }
    }
    if unknown_paint {
        return Ok(Err("page paints vectors or visible text over its images"));
    }
    if paints.is_empty() {
        return Ok(Err("page paints no image"));
    }
    // At 1:1 Poppler's inclusive right and bottom bounds stretch an N×M
    // scan to (N+1)×(M+1), then clip. Copy the decoded samples instead,
    // but only after admitting the complete painting program. In particular,
    // do not change how a stencil or layered image is composited.
    let aligned = match (grids.native_page, paints.as_slice()) {
        (
            Some(page),
            [Paint::Image {
                image,
                soft_mask: None,
                placement,
            }],
        ) => page.aligned_window(*placement, image.width as u32, image.height as u32),
        _ => None,
    };
    if let Some((x, y)) = aligned {
        let (dx, dy) = request
            .slice
            .map_or((0, 0), |s| (s.x as usize, s.y as usize));
        if let Some(Paint::Image { image, .. }) = paints.pop() {
            paints.push(Paint::NativeImage {
                image,
                x: x + dx,
                y: y + dy,
            });
        }
    }
    Ok(Ok(ScanPaintProgram {
        paints,
        compatibility,
    }))
}

fn rect_covers_page(operands: &[Object], ctm: Matrix, page: [f64; 4]) -> bool {
    if !(ctm.b == 0.0 && ctm.c == 0.0 || ctm.a == 0.0 && ctm.d == 0.0) {
        return false;
    }
    let [x, y, w, h] = operands else { return false };
    let [Some(x), Some(y), Some(w), Some(h)] =
        [x, y, w, h].map(|v| object_number(v).map(written_real))
    else {
        return false;
    };
    let (x0, y0) = ctm.transform(x, y);
    let (x1, y1) = ctm.transform(x + w, y + h);
    [x0, y0, x1, y1].iter().all(|v| v.is_finite())
        && x0.min(x1) <= page[0]
        && y0.min(y1) <= page[1]
        && x0.max(x1) >= page[2]
        && y0.max(y1) >= page[3]
}

fn gray_fill(operands: &[Object]) -> Option<[u8; 3]> {
    let gray = operands
        .first()
        .and_then(object_number)
        .filter(|value| (0.0..=1.0).contains(value))?;
    let byte = (gray * 255.0).round() as u8;
    Some([byte; 3])
}

fn rgb_fill(operands: &[Object]) -> Option<[u8; 3]> {
    let channel = |index: usize| {
        operands
            .get(index)
            .and_then(object_number)
            .filter(|value| (0.0..=1.0).contains(value))
            .map(|value| (value * 255.0).round() as u8)
    };
    Some([channel(0)?, channel(1)?, channel(2)?])
}

/// The page's named graphics states.
fn ext_g_states<'a>(
    document: &'a Document,
    resources: &[&'a Dictionary],
) -> HashMap<Vec<u8>, &'a Dictionary> {
    let mut states = HashMap::new();
    for resources in resources {
        if let Some(dictionary) = resources
            .get(b"ExtGState")
            .ok()
            .and_then(|object| resolved_dictionary(document, object))
        {
            for (name, object) in dictionary {
                if let Some(state) = resolved_dictionary(document, object) {
                    states.insert(name.clone(), state);
                }
            }
        }
    }
    states
}

/// Whether a graphics state keeps painting normal and opaque: full opacity,
/// the normal blend, no soft mask, no transfer function and no overprint.
fn normal_opaque_state(document: &Document, state: &Dictionary) -> bool {
    let value = |key: &[u8]| {
        state
            .get(key)
            .ok()
            .and_then(|object| document.resolved(object).ok())
    };
    let opaque = |key: &[u8]| value(key).is_none_or(|object| object_number(object) == Some(1.0));
    let named = |key: &[u8], allowed: &[&[u8]]| {
        value(key).is_none_or(|object| object.as_name().is_ok_and(|name| allowed.contains(&name)))
    };
    let off = |key: &[u8]| value(key).is_none_or(|object| matches!(object.as_bool(), Ok(false)));
    opaque(b"CA")
        && opaque(b"ca")
        && named(b"BM", &[b"Normal", b"Compatible"])
        && named(b"SMask", &[b"None"])
        && named(b"TR", &[b"Identity"])
        && named(b"TR2", &[b"Identity", b"Default"])
        && off(b"OP")
        && off(b"op")
        && off(b"AIS")
}

/// Whether an image placement's integer rectangle covers the whole bitmap.
fn covers_bitmap(grid: &scan_primitives::source_raster::PageGrid, placement: [f64; 6]) -> bool {
    let [da, db, dc, dd, de, df] = grid.device;
    let [a, b, c, d, e, f] = placement;
    let device = [
        da * a + dc * b,
        db * a + dd * b,
        da * c + dc * d,
        db * c + dd * d,
        da * e + dc * f + de,
        db * e + dd * f + df,
    ];
    let (scale_x, shear_y, shear_x, scale_y) = (device[0], device[1], -device[2], -device[3]);
    let (origin_x, origin_y) = (device[2] + device[4], device[3] + device[5]);
    if shear_x != 0.0 || shear_y != 0.0 || !(scale_x > 0.0 && scale_y > 0.0) {
        return false;
    }
    origin_x.floor() <= 0.0
        && origin_y.floor() <= 0.0
        && (scale_x + origin_x).floor() + 1.0 >= grid.width as f64
        && (scale_y + origin_y).floor() + 1.0 >= grid.height as f64
}

pub(crate) const MAX_TRANSPORT_FILTER_STAGES: usize = 8;

pub(crate) fn canonical_transport_filter(name: &[u8]) -> Option<&'static [u8]> {
    match name {
        b"FlateDecode" | b"Fl" => Some(b"FlateDecode"),
        b"ASCII85Decode" | b"A85" => Some(b"ASCII85Decode"),
        b"ASCIIHexDecode" | b"AHx" => Some(b"ASCIIHexDecode"),
        _ => None,
    }
}

/// Every lossless byte filter the stage decoder reads. The viewer and scan
/// cleanup admit only the narrower [`canonical_transport_filter`] set.
fn lossless_byte_filter(name: &[u8]) -> Option<&'static [u8]> {
    match name {
        b"LZWDecode" | b"LZW" => Some(b"LZWDecode"),
        b"RunLengthDecode" | b"RL" => Some(b"RunLengthDecode"),
        _ => canonical_transport_filter(name),
    }
}

pub(crate) fn image_dimensions(document: &Document, dictionary: &Dictionary) -> Option<(u32, u32)> {
    let dimension = |keys: &[&[u8]]| {
        dictionary_value(document, dictionary, keys)
            .and_then(|object| object.as_i64().ok())
            .and_then(|value| u32::try_from(value).ok())
            .filter(|&value| value > 0)
    };
    Some((
        dimension(&[b"Width", b"W"])?,
        dimension(&[b"Height", b"H"])?,
    ))
}

pub(crate) fn image_filters<'a>(
    document: &'a Document,
    dictionary: &'a Dictionary,
) -> Option<Vec<&'a [u8]>> {
    match dictionary_value(document, dictionary, &[b"Filter", b"F"]) {
        None | Some(Object::Null) => Some(Vec::new()),
        Some(Object::Name(name)) => Some(vec![name.as_slice()]),
        Some(Object::Array(values)) => values
            .iter()
            .map(|value| {
                document
                    .resolved(value)
                    .ok()
                    .and_then(|object| object.as_name().ok())
            })
            .collect(),
        Some(_) => None,
    }
}

/// The parameters of each filter stage, or `None` when they do not line up with
/// the filters.
fn image_stage_params<'d>(
    document: &'d Document,
    dictionary: &'d Dictionary,
    stages: usize,
) -> Option<Vec<Option<&'d Dictionary>>> {
    let Some(raw) = dictionary
        .get(b"DecodeParms")
        .ok()
        .or_else(|| dictionary.get(b"DP").ok())
    else {
        return Some(vec![None; stages]);
    };
    match document.resolved(raw).ok()? {
        Object::Null => Some(vec![None; stages]),
        Object::Dictionary(params) if stages == 1 => Some(vec![Some(params)]),
        Object::Array(values) if values.len() == stages => values
            .iter()
            .map(|value| match document.resolved(value).ok()? {
                Object::Dictionary(params) => Some(Some(params)),
                Object::Null => Some(None),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

fn resolve_decode_parms(document: &Document, params: &Dictionary) -> Option<Dictionary> {
    let mut resolved = Dictionary::new();
    for (key, value) in params {
        let object = document.resolved(value).ok()?;
        resolved.set(key.clone(), object.clone());
    }
    Some(resolved)
}

pub(crate) fn decode_transport_stages<'a>(
    document: &Document,
    stream_bytes: &'a [u8],
    filters: &[&[u8]],
    params: &[Option<&Dictionary>],
    max_bytes: usize,
) -> Result<std::borrow::Cow<'a, [u8]>> {
    if filters.is_empty() {
        if stream_bytes.len() > max_bytes {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "image stream exceeds the decode budget",
            ));
        }
        return Ok(std::borrow::Cow::Borrowed(stream_bytes));
    }
    let mut current: std::borrow::Cow<'a, [u8]> = std::borrow::Cow::Borrowed(stream_bytes);
    for (&filter, &stage_parms) in filters.iter().zip(params.iter()) {
        let Some(canonical) = lossless_byte_filter(filter) else {
            return Err("unexpected non-transport filter stage".into());
        };
        let mut dict = Dictionary::new();
        dict.set("Filter", Object::Name(canonical.to_vec()));
        if let Some(parms) = stage_parms {
            let Some(resolved_parms) = resolve_decode_parms(document, parms) else {
                return Err("unresolved DecodeParms entry in transport stage".into());
            };
            dict.set("DecodeParms", Object::Dictionary(resolved_parms));
        }
        let stage = lopdf::Stream::new(dict, current.into_owned());
        let decoded = crate::load_policy::decompressed_stream_with_limit(&stage, max_bytes)
            .map_err(|error| match error {
                lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                    ..
                }) => domain_error(
                    NativeErrorCode::TooLarge,
                    "image stream exceeds the decode budget",
                ),
                other => format!("image stream is not decodable: {other}").into(),
            })?;
        current = std::borrow::Cow::Owned(decoded);
    }
    Ok(current)
}

/// An image XObject as a kernel paint, or why the kernel cannot draw it.
#[allow(clippy::too_many_arguments)]
fn image_paint_read<'d>(
    document: &'d Document,
    stream: &'d lopdf::Stream,
    object_id: Option<ObjectId>,
    scope: &ResourceScope<'_>,
    placement: [f64; 6],
    fill: Option<FillColor>,
    max_pixels: u64,
    compatibility: &mut SampleCompatibility,
    read_stream: &impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
) -> Result<std::result::Result<scan_primitives::source_raster::Paint, &'static str>> {
    use scan_primitives::source_raster::Paint;

    let dictionary = &stream.dict;
    // The JPX sample decoder returns color channels only. Dropping embedded
    // alpha would expose hidden color as opaque ink on the rendered page.
    if has_embedded_opacity(document, dictionary) {
        return Ok(Err("image has embedded opacity"));
    }
    let (stencil, bits) = image_bits(document, dictionary, 8);
    // A JPEG 2000 stream carries its own precision, which its decoder maps to
    // 8-bit samples; the dictionary's BitsPerComponent is optional and unused.
    let jpx = image_filters(document, dictionary).is_some_and(|filters| {
        let transport_count = filters
            .iter()
            .take_while(|name| canonical_transport_filter(name).is_some())
            .count();
        transport_count <= MAX_TRANSPORT_FILTER_STAGES
            && matches!(filters[transport_count..], [b"JPXDecode"])
    });
    let bits = if jpx && !stencil { 8 } else { bits };
    if stencil {
        let fill = match fill {
            Some(FillColor::Gray(rgb)) => {
                if has_default_color_space(document, scope, b"DefaultGray", b"DeviceGray") {
                    return Ok(Err("page remaps DeviceGray with DefaultGray"));
                }
                rgb
            }
            Some(FillColor::Rgb(rgb)) => {
                if has_default_color_space(document, scope, b"DefaultRGB", b"DeviceRGB") {
                    return Ok(Err("page remaps DeviceRGB with DefaultRGB"));
                }
                rgb
            }
            None => return Ok(Err("stencil fill color is not gray or RGB")),
        };
        let inverted = match decode_polarity(document, dictionary, 1) {
            Some(inverted) => inverted,
            None => return Ok(Err("stencil Decode is not default or inverted")),
        };
        let Some(samples) = image_samples_read(
            document,
            stream,
            object_id,
            1,
            1,
            max_pixels,
            compatibility,
            false,
            read_stream,
        )?
        else {
            return Ok(Err("stencil filter is not supported"));
        };
        // Coverage is one where the stencil paints: bit zero by default.
        let coverage = unpack_bits(&samples, |bit| u8::from(bit == inverted));
        return Ok(Ok(Paint::Stencil {
            coverage,
            fill,
            placement,
        }));
    }
    if dictionary.has(b"Mask") {
        return Ok(Err("image has an explicit or color-key mask"));
    }
    let components = match dictionary_value(document, dictionary, &[b"ColorSpace", b"CS"])
        .and_then(|object| object.as_name().ok())
    {
        Some(b"DeviceGray" | b"G") => {
            if has_default_color_space(document, scope, b"DefaultGray", b"DeviceGray") {
                return Ok(Err("page remaps DeviceGray with DefaultGray"));
            }
            1
        }
        Some(b"DeviceRGB" | b"RGB") => {
            if has_default_color_space(document, scope, b"DefaultRGB", b"DeviceRGB") {
                return Ok(Err("page remaps DeviceRGB with DefaultRGB"));
            }
            3
        }
        _ => return Ok(Err("image color space is not DeviceGray or DeviceRGB")),
    };
    if !(bits == 8 || (bits == 1 && components == 1)) {
        return Ok(Err("image bit depth is not supported"));
    }
    let Some(inverted) = decode_polarity(document, dictionary, components) else {
        return Ok(Err("image Decode is not supported"));
    };
    if inverted && components == 3 {
        return Ok(Err("RGB image Decode is not identity"));
    }
    let Some(samples) = image_samples_read(
        document,
        stream,
        object_id,
        components,
        bits as u8,
        max_pixels,
        compatibility,
        false,
        read_stream,
    )?
    else {
        return Ok(Err("image filter is not supported"));
    };
    let mut image = if bits == 1 {
        unpack_bits(&samples, |bit| if bit != inverted { 255 } else { 0 })
    } else {
        let mut plane = plane_of(samples, components);
        if inverted {
            plane
                .samples
                .iter_mut()
                .for_each(|sample| *sample = 255 - *sample);
        }
        plane
    };
    image.interpolate = interpolate(dictionary);
    let soft_mask = match dictionary.get(b"SMask").ok() {
        None => None,
        Some(raw_smask) => match document.resolved(raw_smask).ok() {
            None | Some(Object::Null) => None,
            Some(Object::Name(name)) if name == b"None" => None,
            Some(_) => {
                let Some((mask_id, mask)) = resolve_stream_with_id(document, raw_smask) else {
                    return Ok(Err("image soft mask is not a stream"));
                };
                let (_, mask_bits) = image_bits(document, &mask.dict, 1);
                let gray = dictionary_value(document, &mask.dict, &[b"ColorSpace"])
                    .and_then(|object| object.as_name().ok());
                if mask_bits != 1
                    || gray.is_some_and(|name| name != b"DeviceGray")
                    || mask.dict.has(b"Matte")
                {
                    return Ok(Err("image soft mask is not a one-bit gray mask"));
                }
                let Some(inverted) = decode_polarity(document, &mask.dict, 1) else {
                    return Ok(Err("soft mask Decode is not supported"));
                };
                let Some(samples) = image_samples_read(
                    document,
                    mask,
                    mask_id,
                    1,
                    1,
                    max_pixels,
                    compatibility,
                    false,
                    read_stream,
                )?
                else {
                    return Ok(Err("soft mask filter is not supported"));
                };
                let mut mask_plane =
                    unpack_bits(&samples, |bit| if bit != inverted { 255 } else { 0 });
                mask_plane.interpolate = interpolate(&mask.dict);
                Some(mask_plane)
            }
        },
    };
    if let Some(mask) = &soft_mask {
        if (mask.width, mask.height) != (image.width, image.height) {
            return Ok(Err("soft mask differs from its image in size"));
        }
    }
    Ok(Ok(Paint::Image {
        image,
        soft_mask,
        placement,
    }))
}

/// Whether an image's Decode inverts it: `Some(false)` for default or
/// identity, `Some(true)` for the inverted one-channel map, `None` otherwise.
pub(crate) fn decode_polarity(
    document: &Document,
    dictionary: &Dictionary,
    components: usize,
) -> Option<bool> {
    let Some(decode) = dictionary_value(document, dictionary, &[b"Decode", b"D"]) else {
        return Some(false);
    };
    let values = decode
        .as_array()
        .ok()?
        .iter()
        .map(object_number)
        .collect::<Option<Vec<_>>>()?;
    let identity: Vec<f64> = (0..components).flat_map(|_| [0.0, 1.0]).collect();
    if values == identity {
        Some(false)
    } else if components == 1 && values == [1.0, 0.0] {
        Some(true)
    } else {
        None
    }
}

pub(crate) fn interpolate(dictionary: &Dictionary) -> bool {
    dictionary
        .get(b"Interpolate")
        .or_else(|_| dictionary.get(b"I"))
        .and_then(Object::as_bool)
        .unwrap_or(false)
}

/// An image stream's samples before Decode, through an optional bounded chain
/// of leading transport filters (`FlateDecode`, `ASCII85Decode`, `ASCIIHexDecode`)
/// and the image codec the scan kernel admits, or `None` for an unsupported chain.
#[allow(clippy::too_many_arguments)]
pub(crate) fn image_samples_read<'d>(
    document: &'d Document,
    stream: &'d lopdf::Stream,
    object_id: Option<ObjectId>,
    components: usize,
    bits: u8,
    max_pixels: u64,
    compatibility: &mut SampleCompatibility,
    strict_jpx_header: bool,
    read_stream: &impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
) -> Result<Option<evb_image_codecs::pdf_image_samples::DecodedSamples>> {
    use evb_image_codecs::pdf_image_samples::{
        decode_ccitt_g4, decode_dct, decode_dct_rust_with_color_transform, decode_jbig2_generic,
        decode_jpx, jpeg_adobe_app14_color_transform, DecodedSamples,
    };

    let dictionary = &stream.dict;
    let Some((width, height)) = image_dimensions(document, dictionary) else {
        return Err("image has no valid size".into());
    };
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "image exceeds the raster pixel budget",
        ));
    }
    let Some(filters) = image_filters(document, dictionary) else {
        return Ok(None);
    };
    let Some(stage_params) = image_stage_params(document, dictionary, filters.len()) else {
        return Ok(None);
    };
    let transport_count = filters
        .iter()
        .take_while(|name| canonical_transport_filter(name).is_some())
        .count();
    if transport_count > MAX_TRANSPORT_FILTER_STAGES {
        return Ok(None);
    }
    let transport_filters = &filters[..transport_count];
    let transport_params = &stage_params[..transport_count];
    let codec_filters = &filters[transport_count..];
    let codec_params = stage_params.get(transport_count).copied().flatten();
    let parameter = |key: &[u8]| -> Option<std::result::Result<&Object, ()>> {
        let raw = codec_params?.get(key).ok()?;
        Some(document.resolved(raw).map_err(|_| ()))
    };
    let load_encoded_stream = || -> Result<Cow<'d, Stream>> {
        match object_id {
            Some(id) => {
                read_stream(id, stream, MAX_DECOMPRESSED_PDF_STREAM_BYTES).map_err(|error| {
                    match error {
                        lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                            ..
                        }) => domain_error(
                            NativeErrorCode::TooLarge,
                            "image stream exceeds the decode budget",
                        ),
                        other => format!("image stream could not be read: {other}").into(),
                    }
                })
            }
            None => Ok(Cow::Borrowed(stream)),
        }
    };
    let refuse_cut = |encoded: evb_pdf_tile::CodecData<'_>| {
        if encoded.is_cut() {
            return Err(domain_error(
                NativeErrorCode::DamagedImage,
                "image stream is shorter than its size",
            ));
        }
        Ok(())
    };
    let samples = match codec_filters {
        [] => {
            let loaded = load_encoded_stream()?;
            let data = decode_transport_stages(
                document,
                loaded.content.as_slice(),
                transport_filters,
                transport_params,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            )?;
            let stride = (width as usize)
                .checked_mul(components)
                .and_then(|v| v.checked_mul(usize::from(bits)))
                .map(|v| v.div_ceil(8))
                .ok_or("image row stride overflow")?;
            let expected_bytes = stride
                .checked_mul(height as usize)
                .ok_or("image byte length overflow")?;
            if data.len() < expected_bytes {
                return Err(domain_error(
                    NativeErrorCode::DamagedImage,
                    "image stream is shorter than its size",
                ));
            }
            let mut data = data.into_owned();
            data.truncate(expected_bytes);
            data.shrink_to_fit();
            Some(DecodedSamples {
                width,
                height,
                components: components as u8,
                bits_per_component: bits,
                data,
                matches_poppler: true,
            })
        }
        [b"CCITTFaxDecode" | b"CCF"] => {
            let k = match parameter(b"K") {
                None => 0,
                Some(Ok(object)) => match object.as_i64() {
                    Ok(value) => value,
                    Err(_) => return Ok(None),
                },
                Some(Err(())) => return Ok(None),
            };
            let columns = match parameter(b"Columns") {
                None => 1728,
                Some(Ok(object)) => match object.as_i64() {
                    Ok(value) => value,
                    Err(_) => return Ok(None),
                },
                Some(Err(())) => return Ok(None),
            };
            let rows = match parameter(b"Rows") {
                None | Some(Ok(Object::Null)) => 0,
                Some(Ok(object)) => match object.as_i64() {
                    Ok(value) => value,
                    Err(_) => return Ok(None),
                },
                Some(Err(())) => return Ok(None),
            };
            // Per ISO 32000-1 Table 11, /Rows 0 means the image height is taken
            // from the image dictionary until EOFB or stream end.
            let effective_rows = if rows == 0 { i64::from(height) } else { rows };
            let black_is_1 = match parameter(b"BlackIs1") {
                None => false,
                Some(Ok(object)) => match object.as_bool() {
                    Ok(value) => value,
                    Err(_) => return Ok(None),
                },
                Some(Err(())) => return Ok(None),
            };
            let aligned = match parameter(b"EncodedByteAlign") {
                None => false,
                Some(Ok(object)) => match object.as_bool() {
                    Ok(value) => value,
                    Err(_) => return Ok(None),
                },
                Some(Err(())) => return Ok(None),
            };
            if k >= 0
                || aligned
                || columns != i64::from(width)
                || effective_rows != i64::from(height)
                || bits != 1
            {
                return Ok(None);
            }
            let loaded = load_encoded_stream()?;
            let payload = decode_transport_stages(
                document,
                loaded.content.as_slice(),
                transport_filters,
                transport_params,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            )?;
            refuse_cut(evb_pdf_tile::CodecData::Group4 {
                data: &payload,
                columns: width,
                rows: height,
            })?;
            Some(decode_ccitt_g4(
                &payload, width, height, black_is_1, max_pixels,
            )?)
        }
        [b"JBIG2Decode"] => {
            let has_globals = codec_params.is_some_and(|parameters| {
                dict_has_or_unresolved_jbig2_globals(document, parameters)
            });
            if has_globals || bits != 1 {
                return Ok(None);
            }
            let loaded = load_encoded_stream()?;
            let payload = decode_transport_stages(
                document,
                loaded.content.as_slice(),
                transport_filters,
                transport_params,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            )?;
            // The decoder covers the generic-region streams scans carry; a
            // valid stream outside that subset is drawn by the general renderer.
            decode_jbig2_generic(&payload, width, height, max_pixels).ok()
        }
        [b"DCTDecode" | b"DCT"] if bits == 8 => {
            let color_transform = match parameter(b"ColorTransform") {
                None | Some(Ok(Object::Null)) => None,
                Some(Ok(object)) => match object.as_i64() {
                    Ok(value) => Some(value),
                    Err(_) => return Ok(None),
                },
                Some(Err(())) => return Ok(None),
            };
            let loaded = load_encoded_stream()?;
            let payload = decode_transport_stages(
                document,
                loaded.content.as_slice(),
                transport_filters,
                transport_params,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            )?;
            refuse_cut(evb_pdf_tile::CodecData::Jpeg {
                data: &payload,
                width,
                height,
            })?;
            // Per ISO 32000-1 Table 13, an Adobe APP14 marker overrides PDF
            // /ColorTransform, and /ColorTransform is ignored for 1-component images.
            if components == 3
                && color_transform.is_some()
                && jpeg_adobe_app14_color_transform(&payload).is_none()
            {
                decode_dct_rust_with_color_transform(
                    &payload,
                    width,
                    height,
                    3,
                    color_transform,
                    max_pixels,
                )?
            } else {
                decode_dct(&payload, width, height, components as u8, max_pixels)?
            }
        }
        [b"JPXDecode"] if bits == 8 => {
            let loaded = load_encoded_stream()?;
            let payload = decode_transport_stages(
                document,
                loaded.content.as_slice(),
                transport_filters,
                transport_params,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            )?;
            if strict_jpx_header
                && validate_jpx_header(&payload, width, height, components as u8).is_err()
            {
                return Ok(None);
            }
            refuse_cut(evb_pdf_tile::CodecData::Jpx(&payload))?;
            decode_jpx(&payload, width, height, components as u8, max_pixels)?
        }
        _ => None,
    };
    if samples
        .as_ref()
        .is_some_and(|samples| !samples.matches_poppler)
    {
        *compatibility = SampleCompatibility::Near;
    }
    // A codec that decoded a different component count does not match the dictionary.
    Ok(samples.filter(|samples| usize::from(samples.components) == components))
}

/// An 8-bit plane in kernel layout.
fn plane_of(
    samples: evb_image_codecs::pdf_image_samples::DecodedSamples,
    components: usize,
) -> scan_primitives::source_raster::Plane {
    scan_primitives::source_raster::Plane {
        width: samples.width as usize,
        height: samples.height as usize,
        channels: components,
        samples: samples.data,
        interpolate: false,
    }
}

/// A one-bit plane unpacked to one byte per pixel through `map`.
fn unpack_bits(
    samples: &evb_image_codecs::pdf_image_samples::DecodedSamples,
    map: impl Fn(bool) -> u8,
) -> scan_primitives::source_raster::Plane {
    let (width, height) = (samples.width as usize, samples.height as usize);
    let stride = width.div_ceil(8);
    let zero = map(false);
    let one = map(true);
    let mut lut = [[zero; 8]; 256];
    for (byte, entry) in lut.iter_mut().enumerate() {
        for (bit, slot) in entry.iter_mut().enumerate() {
            if (byte & (0x80 >> bit)) != 0 {
                *slot = one;
            }
        }
    }
    let full_bytes = width / 8;
    let tail_bits = width % 8;
    let mut unpacked = vec![0u8; width * height];
    for (src_row, dst_row) in samples
        .data
        .chunks_exact(stride)
        .take(height)
        .zip(unpacked.chunks_exact_mut(width))
    {
        let (dst_full, dst_tail) = dst_row.split_at_mut(full_bytes * 8);
        for (&byte, dst8) in src_row[..full_bytes]
            .iter()
            .zip(dst_full.chunks_exact_mut(8))
        {
            dst8.copy_from_slice(&lut[byte as usize]);
        }
        if tail_bits > 0 {
            let entry = &lut[src_row[full_bytes] as usize];
            dst_tail.copy_from_slice(&entry[..tail_bits]);
        }
    }
    scan_primitives::source_raster::Plane {
        width,
        height,
        channels: 1,
        samples: unpacked,
        interpolate: false,
    }
}

const DEFAULT_MRC_DECODED_MAX_PIXELS: u64 = 160_000_000;
const HARD_MRC_DECODED_MAX_PIXELS: u64 = 160_000_000;
const DEFAULT_MRC_DECODED_MAX_MEMORY_BYTES: u64 = 512 * 1024 * 1024;
const HARD_MRC_DECODED_MAX_MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
const JPX_HEADER_PROBE_BYTES: usize = 64 * 1024;
const PNG_ENCODER_OVERHEAD_BYTES: u64 = 512 * 1024;

#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MrcBackgroundFormat {
    #[default]
    Png,
    Ppm,
}

impl MrcBackgroundFormat {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Ppm => "ppm",
        }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MrcSelectionMaskFormat {
    #[default]
    Png,
    Pbm,
}

impl MrcSelectionMaskFormat {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Pbm => "pbm",
        }
    }
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExtractMrcDecodedRequest {
    pub(crate) page_number: u32,
    pub(crate) layer: MrcLayerRole,
    #[serde(default)]
    pub(crate) background_format: MrcBackgroundFormat,
    #[serde(default)]
    pub(crate) selection_mask_format: MrcSelectionMaskFormat,
    #[serde(default)]
    pub(crate) max_pixels: Option<u64>,
    #[serde(default)]
    pub(crate) max_memory_bytes: Option<u64>,
}

#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExtractMrcDecodedLayerReceipt {
    pub(crate) page_number: u32,
    pub(crate) layer: MrcLayerRole,
    pub(crate) format: &'static str,
    pub(crate) object_number: u32,
    pub(crate) generation_number: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parent_object_number: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parent_generation_number: Option<u16>,
    pub(crate) width_px: u32,
    pub(crate) height_px: u32,
    pub(crate) bits_per_component: u8,
    pub(crate) channels: u8,
    pub(crate) dpi: i64,
    pub(crate) physical_dpi: f64,
    pub(crate) user_unit: f64,
    pub(crate) background_dpi: i64,
    pub(crate) background_physical_dpi: f64,
    pub(crate) background_width_px: u32,
    pub(crate) background_height_px: u32,
    pub(crate) foreground_dpi: i64,
    pub(crate) foreground_physical_dpi: f64,
    pub(crate) foreground_width_px: u32,
    pub(crate) foreground_height_px: u32,
    pub(crate) selection_mask_decode: &'static str,
    pub(crate) source_decode_polarity: &'static str,
    pub(crate) sample_compatibility: SampleCompatibility,
    pub(crate) byte_length: u64,
    pub(crate) estimated_memory_bytes: u64,
}

#[derive(Serialize, Debug, PartialEq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(crate) enum ExtractMrcDecodedOutcome {
    #[serde(rename = "extracted")]
    Extracted(ExtractMrcDecodedLayerReceipt),
    #[serde(rename = "unsupported")]
    Unsupported { reason: &'static str },
    #[serde(rename = "failed")]
    Failed { code: &'static str, message: String },
}

/// The highest bit depth among the channels of a JP2 file or a raw codestream.
fn jpx_depth(bytes: &[u8]) -> Option<u8> {
    const SOC_SIZ: [u8; 4] = [0xFF, 0x4F, 0xFF, 0x51];
    let word = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let mut start = 0usize;
    while bytes.get(start..start + 4)? != SOC_SIZ {
        let (length, header) = match word(start)? {
            // The last box runs to the end of the data.
            0 => (bytes.len() - start, 8),
            1 => (
                usize::try_from((u64::from(word(start + 8)?) << 32) | u64::from(word(start + 12)?))
                    .ok()?,
                16,
            ),
            length => (length as usize, 8),
        };
        if bytes.get(start + 4..start + 8)? == b"jp2c" {
            start += header;
            if bytes.get(start..start + 4)? != SOC_SIZ {
                return None;
            }
            break;
        }
        if length < header {
            return None;
        }
        start = start.checked_add(length)?;
    }
    let siz = &bytes[start..];
    let channels = usize::from(u16::from_be_bytes(siz.get(40..42)?.try_into().ok()?));
    siz.get(42..42 + channels * 3)?
        .chunks_exact(3)
        .map(|channel| (channel[0] & 0x7F) + 1)
        .max()
}

/// Whether the JPEG 2000 image `id` holds more than 8 bits per color.
pub(crate) fn jpx_is_deep<S: ByteSource>(source: &crate::SourcePdf<S>, id: ObjectId) -> bool {
    let depth = || -> Option<u8> {
        let stream = source.document.get_object(id).ok()?.as_stream().ok()?;
        let loaded = source
            .with_bytes(id, stream, MAX_DECOMPRESSED_PDF_STREAM_BYTES)
            .ok()?;
        jpx_depth(
            &exact_scan_payload(
                &source.document,
                &stream.dict,
                &loaded.content,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            )
            .ok()?,
        )
    };
    depth().is_some_and(|bits| bits > 8)
}

/// Validates a JP2 box container or raw J2K codestream header against expected
/// dictionary dimensions, component count, 8-bit unsigned precision, and absence
/// of embedded alpha (`cdef`), palette (`pclr`), or ICC profile (`colr` METH 2/3).
fn validate_jpx_header(
    bytes: &[u8],
    expected_width: u32,
    expected_height: u32,
    expected_components: u8,
) -> std::result::Result<(), &'static str> {
    const JP2_SIG: &[u8; 12] = &[
        0x00, 0x00, 0x00, 0x0C, b'j', b'P', b' ', b' ', 0x0D, 0x0A, 0x87, 0x0A,
    ];
    if bytes.starts_with(JP2_SIG) {
        let mut pos = JP2_SIG.len();
        let mut saw_ihdr = false;
        let mut variable_bpc = false;
        let mut saw_bpcc = false;
        while pos + 8 <= bytes.len() {
            let raw_len =
                u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
            let box_type = &bytes[pos + 4..pos + 8];
            let (header_len, box_end) = if raw_len == 0 {
                (8usize, bytes.len())
            } else if raw_len == 1 {
                if pos + 16 > bytes.len() {
                    return Err("invalid-jpx-header");
                }
                let ext = u64::from_be_bytes([
                    bytes[pos + 8],
                    bytes[pos + 9],
                    bytes[pos + 10],
                    bytes[pos + 11],
                    bytes[pos + 12],
                    bytes[pos + 13],
                    bytes[pos + 14],
                    bytes[pos + 15],
                ]);
                let ext = usize::try_from(ext).map_err(|_| "invalid-jpx-header")?;
                if ext < 16 {
                    return Err("invalid-jpx-header");
                }
                (16usize, pos.saturating_add(ext).min(bytes.len()))
            } else if raw_len >= 8 {
                (
                    8usize,
                    pos.saturating_add(raw_len as usize).min(bytes.len()),
                )
            } else {
                return Err("invalid-jpx-header");
            };
            if box_type == b"jp2h" {
                let mut sp = pos + header_len;
                while sp + 8 <= box_end {
                    let sl = u32::from_be_bytes([
                        bytes[sp],
                        bytes[sp + 1],
                        bytes[sp + 2],
                        bytes[sp + 3],
                    ]);
                    let st = &bytes[sp + 4..sp + 8];
                    let (sh, send) = if sl == 0 {
                        (8usize, box_end)
                    } else if sl >= 8 {
                        (8usize, sp.saturating_add(sl as usize).min(box_end))
                    } else {
                        return Err("invalid-jpx-header");
                    };
                    let payload = &bytes[sp + sh..send];
                    match st {
                        b"ihdr" => {
                            if payload.len() < 11 {
                                return Err("invalid-jpx-header");
                            }
                            let h = u32::from_be_bytes([
                                payload[0], payload[1], payload[2], payload[3],
                            ]);
                            let w = u32::from_be_bytes([
                                payload[4], payload[5], payload[6], payload[7],
                            ]);
                            let nc = u16::from_be_bytes([payload[8], payload[9]]);
                            let bpc = payload[10];
                            if w != expected_width || h != expected_height {
                                return Err("jpx-dimension-mismatch");
                            }
                            if nc != u16::from(expected_components) {
                                return Err(if nc == u16::from(expected_components) + 1 {
                                    "jpx-alpha"
                                } else {
                                    "unsupported-color-space"
                                });
                            }
                            if bpc == 0xFF {
                                variable_bpc = true;
                            } else if bpc != 7 {
                                return Err("unsupported-bit-depth");
                            }
                            saw_ihdr = true;
                        }
                        b"bpcc" => {
                            if payload.len() != usize::from(expected_components)
                                || payload.iter().any(|&b| b != 7)
                            {
                                return Err("unsupported-bit-depth");
                            }
                            saw_bpcc = true;
                        }
                        b"cdef" => {
                            if payload.len() < 2 {
                                return Err("invalid-jpx-header");
                            }
                            let n = usize::from(u16::from_be_bytes([payload[0], payload[1]]));
                            if payload.len() < 2 + n * 6 {
                                return Err("invalid-jpx-header");
                            }
                            for idx in 0..n {
                                let base = 2 + idx * 6;
                                let typ =
                                    u16::from_be_bytes([payload[base + 2], payload[base + 3]]);
                                if typ != 0 {
                                    return Err("jpx-alpha");
                                }
                            }
                        }
                        b"colr" => {
                            if payload.len() < 3 {
                                return Err("invalid-jpx-header");
                            }
                            match payload[0] {
                                1 => {
                                    if payload.len() < 7 {
                                        return Err("invalid-jpx-header");
                                    }
                                    let enumcs = u32::from_be_bytes([
                                        payload[3], payload[4], payload[5], payload[6],
                                    ]);
                                    let ok = match expected_components {
                                        1 => enumcs == 17,
                                        3 => matches!(enumcs, 16 | 18),
                                        _ => false,
                                    };
                                    if !ok {
                                        return Err("unsupported-color-space");
                                    }
                                }
                                2 | 3 => return Err("unsupported-color-space"),
                                _ => return Err("unsupported-color-space"),
                            }
                        }
                        b"pclr" => return Err("unsupported-color-space"),
                        _ => {}
                    }
                    if send <= sp {
                        break;
                    }
                    sp = send;
                }
            }
            if box_type == b"jp2c" {
                break;
            }
            if box_end <= pos {
                break;
            }
            pos = box_end;
        }
        if !saw_ihdr || (variable_bpc && !saw_bpcc) {
            return Err("invalid-jpx-header");
        }
        return Ok(());
    }
    // Raw J2K codestream: SOC (FF 4F) + SIZ (FF 51).
    if bytes.len() >= 42
        && bytes[0] == 0xFF
        && bytes[1] == 0x4F
        && bytes[2] == 0xFF
        && bytes[3] == 0x51
    {
        let lsiz = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        if lsiz < 38 || 4 + lsiz > bytes.len() {
            return Err("invalid-jpx-header");
        }
        let xsiz = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let ysiz = u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let xosiz = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let yosiz = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        let csiz = u16::from_be_bytes([bytes[40], bytes[41]]);
        if xsiz.saturating_sub(xosiz) != expected_width
            || ysiz.saturating_sub(yosiz) != expected_height
        {
            return Err("jpx-dimension-mismatch");
        }
        if csiz != u16::from(expected_components) {
            return Err(if csiz == u16::from(expected_components) + 1 {
                "jpx-alpha"
            } else {
                "unsupported-color-space"
            });
        }
        let needed = 42 + usize::from(csiz) * 3;
        if needed > 4 + lsiz || needed > bytes.len() {
            return Err("invalid-jpx-header");
        }
        for idx in 0..usize::from(csiz) {
            let ssiz = bytes[42 + idx * 3];
            if ssiz != 7 {
                return Err("unsupported-bit-depth");
            }
        }
        return Ok(());
    }
    Err("invalid-jpx-header")
}

struct CountingWriter<W> {
    inner: W,
    bytes: u64,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.bytes = self.bytes.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn placements_match(left: [f64; 6], right: [f64; 6]) -> bool {
    left.iter()
        .zip(right.iter())
        .all(|(a, b)| a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-6)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EffectiveStreamColorSpaceScope {
    unestablished: bool,
    remaps_stream_default: bool,
}

fn effective_occurrence_scope_for_stream(
    document: &Document,
    stream: &Stream,
    is_smask: bool,
    occ_scope: OccurrenceColorSpaceScope,
) -> EffectiveStreamColorSpaceScope {
    let resolved_name =
        dictionary_value(document, &stream.dict, &[b"ColorSpace", b"CS"]).and_then(|cs| match cs {
            Object::Name(name) => Some(name.as_slice()),
            Object::Array(items) if items.len() == 1 => document
                .resolved(&items[0])
                .ok()
                .and_then(|obj| obj.as_name().ok()),
            _ => None,
        });
    let remaps_stream_default = match resolved_name {
        Some(b"DeviceGray" | b"G") => occ_scope.remaps_default_gray,
        Some(b"DeviceRGB" | b"RGB") => occ_scope.remaps_default_rgb,
        Some(b"DeviceCMYK" | b"CMYK") => occ_scope.remaps_default_cmyk,
        None if is_smask && !stream.dict.has(b"ColorSpace") && !stream.dict.has(b"CS") => {
            occ_scope.remaps_default_gray
        }
        _ => false,
    };
    EffectiveStreamColorSpaceScope {
        unestablished: occ_scope.unestablished,
        remaps_stream_default,
    }
}

fn validate_i3_device_color_space(
    document: &Document,
    dictionary: &Dictionary,
    occ_scope: OccurrenceColorSpaceScope,
) -> std::result::Result<u8, &'static str> {
    if occ_scope.unestablished {
        return Err("unsupported-color-space");
    }
    let Some(cs) = dictionary_value(document, dictionary, &[b"ColorSpace", b"CS"]) else {
        return Err("unsupported-color-space");
    };
    let resolved_name = match cs {
        Object::Name(name) => Some(name.as_slice()),
        Object::Array(items) if items.len() == 1 => document
            .resolved(&items[0])
            .ok()
            .and_then(|obj| obj.as_name().ok()),
        _ => None,
    };
    match resolved_name {
        Some(b"DeviceGray" | b"G") => {
            if occ_scope.remaps_default_gray {
                return Err("unsupported-color-space");
            }
            Ok(1)
        }
        Some(b"DeviceRGB" | b"RGB") => {
            if occ_scope.remaps_default_rgb {
                return Err("unsupported-color-space");
            }
            Ok(3)
        }
        _ => Err("unsupported-color-space"),
    }
}

fn validate_i3_decode_parms_structure<'a>(
    document: &'a Document,
    dictionary: &'a Dictionary,
    filters: &[&[u8]],
) -> std::result::Result<Vec<Option<&'a Dictionary>>, &'static str> {
    let raw = dictionary
        .get(b"DecodeParms")
        .ok()
        .or_else(|| dictionary.get(b"DP").ok());
    let stage_params = match raw {
        None => vec![None; filters.len()],
        Some(raw) => match document.resolved(raw) {
            Err(_) => return Err("unresolved-decode-parms"),
            Ok(Object::Null) => vec![None; filters.len()],
            Ok(Object::Dictionary(dict)) if filters.len() == 1 => vec![Some(dict)],
            Ok(Object::Array(values)) if values.len() == filters.len() => {
                let mut parsed = Vec::with_capacity(values.len());
                for value in values {
                    match document.resolved(value) {
                        Ok(Object::Dictionary(dict)) => parsed.push(Some(dict)),
                        Ok(Object::Null) => parsed.push(None),
                        Ok(_) | Err(_) => return Err("unresolved-decode-parms"),
                    }
                }
                parsed
            }
            Ok(_) => return Err("unresolved-decode-parms"),
        },
    };
    for &opt_dict in &stage_params {
        if let Some(dict) = opt_dict {
            if resolve_decode_parms(document, dict).is_none() {
                return Err("unresolved-decode-parms");
            }
        }
    }
    Ok(stage_params)
}

fn estimate_i3_memory_bytes(
    layer: MrcLayerRole,
    width: u32,
    height: u32,
    channels: u8,
    compressed_len: u64,
    transport_count: usize,
    codec: Option<&[u8]>,
    background_format: MrcBackgroundFormat,
    selection_mask_format: MrcSelectionMaskFormat,
) -> Option<u64> {
    let w = u64::from(width);
    let h = u64::from(height);
    let pixels = w.checked_mul(h)?;
    match layer {
        MrcLayerRole::Foreground => {
            // Streams unaltered JP2 via copy_stream_range after bounded 64 KiB header probe.
            Some((JPX_HEADER_PROBE_BYTES as u64).saturating_add(64 * 1024))
        }
        MrcLayerRole::SelectionMask => {
            let stride = w.div_ceil(8);
            let packed_plane = stride.checked_mul(h)?;
            let transport_buf = if transport_count > 0 {
                packed_plane.max(compressed_len)
            } else {
                0
            };
            let codec_workspace = packed_plane.checked_mul(2)?.checked_add(256 * 1024)?;
            // One expanded gray8 row plus PNG deflate buffer.
            let encoder_buf = match selection_mask_format {
                MrcSelectionMaskFormat::Png => {
                    w.checked_mul(2)?.checked_add(PNG_ENCODER_OVERHEAD_BYTES)?
                }
                MrcSelectionMaskFormat::Pbm => stride.checked_add(128 * 1024)?,
            };
            compressed_len
                .checked_add(transport_buf)?
                .checked_add(packed_plane)?
                .checked_add(codec_workspace)?
                .checked_add(encoder_buf)
        }
        MrcLayerRole::Background => {
            let decoded_plane = pixels.checked_mul(u64::from(channels))?;
            let transport_buf = if transport_count > 0 {
                decoded_plane.max(compressed_len)
            } else {
                0
            };
            let codec_workspace = match codec {
                Some(b"JPXDecode") => decoded_plane.checked_mul(4)?,
                Some(b"DCTDecode" | b"DCT") => decoded_plane.checked_mul(2)?,
                _ => decoded_plane,
            };
            let encoder_buf = match background_format {
                MrcBackgroundFormat::Png => w
                    .checked_mul(u64::from(channels))?
                    .checked_mul(2)?
                    .checked_add(PNG_ENCODER_OVERHEAD_BYTES)?,
                MrcBackgroundFormat::Ppm => w.checked_mul(3)?.checked_add(128 * 1024)?,
            };
            compressed_len
                .checked_add(transport_buf)?
                .checked_add(decoded_plane)?
                .checked_add(codec_workspace)?
                .checked_add(encoder_buf)
        }
    }
}

/// Operation 48 (`extractMrcDecodedFile`, I3) over a reusable `ScanCleanupSourceSession`.
/// Validates the full three-plane MRC selection from same-revision I1, refuses
/// ambiguous/hidden/incomplete/unsupported cohorts (including `jbig2-globals`
/// on the true JBIG2 stage), admits memory with checked `u64` arithmetic before
/// allocation, and decodes/streams ONLY the requested layer to `output`.
pub(crate) fn extract_mrc_decoded_session<S: ByteSource>(
    session: &mut ScanCleanupSourceSession<S>,
    request_json: &[u8],
    output: &mut impl Write,
) -> Result<ExtractMrcDecodedOutcome> {
    let request: ExtractMrcDecodedRequest =
        crate::parse_json_sidecar_bytes(request_json, "MRC decoded extraction request")?;
    if request.page_number == 0 {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "MRC decoded extraction pageNumber must be positive",
        ));
    }
    let max_pixels = request
        .max_pixels
        .unwrap_or(DEFAULT_MRC_DECODED_MAX_PIXELS)
        .min(HARD_MRC_DECODED_MAX_PIXELS);
    let max_memory_bytes = request
        .max_memory_bytes
        .unwrap_or(DEFAULT_MRC_DECODED_MAX_MEMORY_BYTES)
        .min(HARD_MRC_DECODED_MAX_MEMORY_BYTES);
    if max_pixels == 0 || max_memory_bytes == 0 {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "MRC decoded extraction budgets must be positive",
        ));
    }

    let resolved = session.ensure_pages_loaded(&[request.page_number])?;
    let &(_, page_id, _) = resolved.first().ok_or_else(|| {
        domain_error(
            NativeErrorCode::InvalidRequest,
            "Requested MRC extraction page was not found",
        )
    })?;

    let pdf = session.source();
    let document = &pdf.document;
    let user_unit = crate::resolve_page_user_unit(pdf, page_id)?;

    let inventory = page_raster_inventory_read(
        document,
        page_id,
        MAX_DECOMPRESSED_PDF_STREAM_BYTES,
        |id, stream, max_bytes| pdf.with_bytes(id, stream, max_bytes),
        |id, stream| {
            id.and_then(|object_id| {
                pdf.stream_range(object_id)
                    .map(|(_, _, range_len)| range_len)
            })
            .or_else(|| in_memory_stream_length(id, stream))
        },
    )?;
    if !inventory.complete {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "incomplete-inventory",
        });
    }

    // Eligible rows matching `extractPdfMrcLayers.ts:toI1MrcRows` + `selectPdfMrcRows`,
    // explicitly excluding images painted inside ExtGState transparency groups.
    let eligible: Vec<&RasterUse> = inventory
        .uses
        .iter()
        .filter(|row| {
            !row.in_soft_mask_group
                && row.width_px > 0
                && row.height_px > 0
                && row.bits_per_component > 0
                && row.object_number > 0
                && row.x_ppi.min(row.y_ppi) > 0
        })
        .collect();

    let mut candidate_index: Option<usize> = None;
    let mut best_area: i128 = -1;
    let mut is_stencil = false;
    for (idx, row) in eligible.iter().enumerate() {
        if row.kind != "smask" || row.bits_per_component != 1 {
            continue;
        }
        let area = i128::from(row.width_px) * i128::from(row.height_px);
        if area > best_area {
            best_area = area;
            candidate_index = Some(idx);
        }
    }
    if candidate_index.is_none() {
        for (idx, row) in eligible.iter().enumerate() {
            if row.kind != "stencil" || row.bits_per_component != 1 {
                continue;
            }
            let area = i128::from(row.width_px) * i128::from(row.height_px);
            if area > best_area {
                best_area = area;
                candidate_index = Some(idx);
                is_stencil = true;
            }
        }
    }
    let Some(mask_idx) = candidate_index else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "no-mrc-selection-mask",
        });
    };
    let selection = eligible[mask_idx];
    let foreground = if is_stencil {
        if request.layer == MrcLayerRole::Foreground {
            return Ok(ExtractMrcDecodedOutcome::Unsupported {
                reason: "no-mrc-foreground",
            });
        }
        None
    } else {
        let Some(fg) = mask_idx
            .checked_sub(1)
            .and_then(|prev| eligible.get(prev).copied())
            .filter(|fg| {
                fg.kind == "image"
                    && fg.width_px == selection.width_px
                    && fg.height_px == selection.height_px
                    && fg.object_number == selection.object_number
                    && fg.generation_number == selection.generation_number
            })
        else {
            return Ok(ExtractMrcDecodedOutcome::Unsupported {
                reason: "no-mrc-foreground",
            });
        };
        Some(fg)
    };
    let selection_dpi = selection.x_ppi.min(selection.y_ppi);
    let selection_aspect = selection.width_px as f64 / selection.height_px as f64;
    let mut bg_candidates: Vec<&RasterUse> = eligible
        .iter()
        .copied()
        .filter(|row| {
            row.image_ordinal != selection.image_ordinal
                && foreground.is_none_or(|fg| row.image_ordinal != fg.image_ordinal)
                && row.kind == "image"
                && row.bits_per_component > 1
                && row.x_ppi.min(row.y_ppi) <= selection_dpi
                && (((row.width_px as f64 / row.height_px as f64) / selection_aspect) - 1.0).abs()
                    <= 0.02
        })
        .collect();
    bg_candidates.sort_by(|left, right| {
        let right_area = i128::from(right.width_px) * i128::from(right.height_px);
        let left_area = i128::from(left.width_px) * i128::from(left.height_px);
        right_area.cmp(&left_area)
    });
    let Some(background) = bg_candidates.first().copied() else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "no-mrc-background",
        });
    };

    if background.actual_object_number == 0
        || foreground.is_some_and(|fg| fg.actual_object_number == 0)
        || selection.actual_object_number == 0
    {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "ambiguous-mrc-rows",
        });
    }
    let bg_id: ObjectId = (
        background.actual_object_number,
        background.actual_generation_number,
    );
    let fg_id: Option<ObjectId> =
        foreground.map(|fg| (fg.actual_object_number, fg.actual_generation_number));
    let mask_id: ObjectId = (
        selection.actual_object_number,
        selection.actual_generation_number,
    );
    if bg_id == mask_id || fg_id.is_some_and(|id| bg_id == id || id == mask_id) {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "ambiguous-mrc-rows",
        });
    }
    let (Some(&bg_scope), Some(&mask_scope)) = (
        inventory
            .color_space_scopes
            .get(background.image_ordinal as usize),
        inventory
            .color_space_scopes
            .get(selection.image_ordinal as usize),
    ) else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-color-space",
        });
    };
    let fg_scope = match foreground {
        Some(fg) => match inventory.color_space_scopes.get(fg.image_ordinal as usize) {
            Some(&scope) => Some(scope),
            None => {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "unsupported-color-space",
                });
            }
        },
        None => None,
    };
    let (Some(bg_stream), Some(mask_stream)) = (
        document
            .objects
            .get(&bg_id)
            .and_then(|obj| obj.as_stream().ok()),
        document
            .objects
            .get(&mask_id)
            .and_then(|obj| obj.as_stream().ok()),
    ) else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "ambiguous-mrc-rows",
        });
    };
    let fg_stream = match fg_id {
        Some(id) => match document
            .objects
            .get(&id)
            .and_then(|obj| obj.as_stream().ok())
        {
            Some(stream) => Some(stream),
            None => {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "ambiguous-mrc-rows",
                });
            }
        },
        None => None,
    };
    let bg_eff_scope = effective_occurrence_scope_for_stream(document, bg_stream, false, bg_scope);
    let mask_eff_scope =
        effective_occurrence_scope_for_stream(document, mask_stream, !is_stencil, mask_scope);
    // Reject ambiguous streams whose painted occurrences conflict in role, parent,
    // placement (CTM), or effective color-space resource scope for that stream's color space.
    let role_is_ambiguous =
        |actual_id: ObjectId,
         stream: &Stream,
         is_smask: bool,
         expected_kind: &str,
         expected_parent: ObjectId,
         expected_placement: [f64; 6],
         expected_scope: EffectiveStreamColorSpaceScope| {
            inventory.uses.iter().enumerate().any(|(idx, row)| {
                (row.actual_object_number, row.actual_generation_number) == actual_id
                    && (row.in_soft_mask_group
                        || row.kind != expected_kind
                        || (row.object_number, row.generation_number) != expected_parent
                        || !placements_match(row.placement, expected_placement)
                        || inventory.color_space_scopes.get(idx).copied().map(|scope| {
                            effective_occurrence_scope_for_stream(document, stream, is_smask, scope)
                        }) != Some(expected_scope))
            })
        };
    let fg_ambiguous = match (foreground, fg_id, fg_stream, fg_scope) {
        (Some(fg), Some(id), Some(stream), Some(scope)) => {
            let fg_eff_scope =
                effective_occurrence_scope_for_stream(document, stream, false, scope);
            role_is_ambiguous(id, stream, false, "image", id, fg.placement, fg_eff_scope)
        }
        _ => false,
    };
    let mask_expected_kind = if is_stencil { "stencil" } else { "smask" };
    let mask_expected_parent = fg_id.unwrap_or(mask_id);
    if role_is_ambiguous(
        bg_id,
        bg_stream,
        false,
        "image",
        bg_id,
        background.placement,
        bg_eff_scope,
    ) || fg_ambiguous
        || role_is_ambiguous(
            mask_id,
            mask_stream,
            !is_stencil,
            mask_expected_kind,
            mask_expected_parent,
            selection.placement,
            mask_eff_scope,
        )
    {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "ambiguous-mrc-rows",
        });
    }

    if is_stencil {
        let is_image_mask = dictionary_value(document, &mask_stream.dict, &[b"ImageMask", b"IM"])
            .and_then(|obj| obj.as_bool().ok())
            == Some(true);
        if !is_image_mask {
            return Ok(ExtractMrcDecodedOutcome::Unsupported {
                reason: "ambiguous-mrc-rows",
            });
        }
    } else if let Some(stream) = fg_stream {
        // Verify true direct /SMask parent linkage on foreground stream.
        let active_smask_id = stream
            .dict
            .get(b"SMask")
            .ok()
            .and_then(|obj| resolve_stream_with_id(document, obj))
            .and_then(|(id, _)| id);
        if active_smask_id != Some(mask_id) {
            return Ok(ExtractMrcDecodedOutcome::Unsupported {
                reason: "ambiguous-mrc-rows",
            });
        }
    }

    // Refuse hidden candidates.
    let oc = OptionalContent::read(document);
    let mut oc_check = RasterInventory::new();
    for stream in [Some(bg_stream), fg_stream, Some(mask_stream)]
        .into_iter()
        .flatten()
    {
        if let Ok(layer) = stream.dict.get(b"OC") {
            if !oc.visible(document, layer, &mut oc_check) || !oc_check.complete {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "hidden-mrc-candidate",
                });
            }
        }
    }

    // 1. Validate selection mask FIRST (including true JBIG2 stage /JBIG2Globals).
    let Some(mask_filter_names) = extract_stream_filters(document, &mask_stream.dict) else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-filter",
        });
    };
    if jbig2_stage_has_globals(document, &mask_stream.dict, &mask_filter_names) {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "jbig2-globals",
        });
    }
    let (mask_w, mask_h) = match (
        u32::try_from(selection.width_px).ok(),
        u32::try_from(selection.height_px).ok(),
    ) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ => {
            return Ok(ExtractMrcDecodedOutcome::Unsupported {
                reason: "unsupported-dimensions",
            });
        }
    };
    let (_, mask_bpc) = image_bits(document, &mask_stream.dict, 1);
    let mask_cs_name = dictionary_value(document, &mask_stream.dict, &[b"ColorSpace", b"CS"])
        .and_then(|obj| obj.as_name().ok());
    let mask_cs_present = mask_stream.dict.has(b"ColorSpace") || mask_stream.dict.has(b"CS");
    if mask_bpc != 1
        || (mask_cs_present && !matches!(mask_cs_name, Some(b"DeviceGray" | b"G")))
        || mask_scope.unestablished
        || mask_scope.remaps_default_gray
        || mask_stream.dict.has(b"Matte")
        || has_embedded_opacity(document, &mask_stream.dict)
    {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-color-space",
        });
    }
    let Some(mask_inverted) = decode_polarity(document, &mask_stream.dict, 1) else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-decode",
        });
    };
    let Some(mask_raw_filters) = image_filters(document, &mask_stream.dict) else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-filter",
        });
    };
    let mask_stage_params =
        match validate_i3_decode_parms_structure(document, &mask_stream.dict, &mask_raw_filters) {
            Ok(params) => params,
            Err(reason) => return Ok(ExtractMrcDecodedOutcome::Unsupported { reason }),
        };
    let mask_transport_count = mask_raw_filters
        .iter()
        .take_while(|name| canonical_transport_filter(name).is_some())
        .count();
    if mask_transport_count > MAX_TRANSPORT_FILTER_STAGES {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-filter",
        });
    }
    let mask_codec_filters = &mask_raw_filters[mask_transport_count..];
    match mask_codec_filters {
        [] | [b"JBIG2Decode"] => {}
        [b"CCITTFaxDecode" | b"CCF"] => {
            let parms = mask_stage_params
                .get(mask_transport_count)
                .copied()
                .flatten();
            let param = |key: &[u8]| {
                parms
                    .and_then(|d| d.get(key).ok())
                    .and_then(|o| document.resolved(o).ok())
            };
            let k = param(b"K").and_then(|o| o.as_i64().ok()).unwrap_or(0);
            let cols = param(b"Columns")
                .and_then(|o| o.as_i64().ok())
                .unwrap_or(1728);
            let rows = param(b"Rows").and_then(|o| o.as_i64().ok()).unwrap_or(0);
            let eff_rows = if rows == 0 { i64::from(mask_h) } else { rows };
            let aligned = param(b"EncodedByteAlign")
                .and_then(|o| o.as_bool().ok())
                .unwrap_or(false);
            if k >= 0 || aligned || cols != i64::from(mask_w) || eff_rows != i64::from(mask_h) {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "unsupported-filter",
                });
            }
        }
        _ => {
            return Ok(ExtractMrcDecodedOutcome::Unsupported {
                reason: "unsupported-filter",
            });
        }
    }

    // 2. Validate foreground stream (3-layer /SMask MRC only: unaltered straight JPXDecode without alpha/ICC/Decode).
    let (fg_w, fg_h, fg_components, fg_range_len) =
        if let (Some(foreground), Some(fg_id), Some(fg_stream), Some(fg_scope)) =
            (foreground, fg_id, fg_stream, fg_scope)
        {
            let (fg_w, fg_h) = match (
                u32::try_from(foreground.width_px).ok(),
                u32::try_from(foreground.height_px).ok(),
            ) {
                (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
                _ => {
                    return Ok(ExtractMrcDecodedOutcome::Unsupported {
                        reason: "unsupported-dimensions",
                    });
                }
            };
            let Some(fg_filter_names) = extract_stream_filters(document, &fg_stream.dict) else {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "unsupported-filter",
                });
            };
            if fg_filter_names.len() > 1 && fg_filter_names.iter().any(|f| f == "JPXDecode") {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "transport-wrapped-jpx",
                });
            }
            if fg_filter_names.len() != 1 || fg_filter_names[0] != "JPXDecode" {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "unsupported-foreground-filter",
                });
            }
            if has_embedded_opacity(document, &fg_stream.dict) {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "jpx-alpha",
                });
            }
            let fg_components =
                match validate_i3_device_color_space(document, &fg_stream.dict, fg_scope) {
                    Ok(c) => c,
                    Err(reason) => return Ok(ExtractMrcDecodedOutcome::Unsupported { reason }),
                };
            if decode_polarity(document, &fg_stream.dict, usize::from(fg_components)) != Some(false)
            {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "unsupported-decode",
                });
            }
            let Some((_, _, fg_range_len)) = pdf.stream_range(fg_id) else {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "ambiguous-mrc-rows",
                });
            };
            if fg_range_len == 0 {
                return Ok(ExtractMrcDecodedOutcome::Unsupported {
                    reason: "invalid-jpx-header",
                });
            }
            let fg_header_bytes = pdf.raw_stream_prefix(fg_id, JPX_HEADER_PROBE_BYTES)?;
            if let Err(reason) = validate_jpx_header(&fg_header_bytes, fg_w, fg_h, fg_components) {
                return Ok(ExtractMrcDecodedOutcome::Unsupported { reason });
            }
            (fg_w, fg_h, fg_components, fg_range_len)
        } else {
            (mask_w, mask_h, 1u8, 0u64)
        };

    // 3. Validate background stream.
    let (bg_w, bg_h) = match (
        u32::try_from(background.width_px).ok(),
        u32::try_from(background.height_px).ok(),
    ) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ => {
            return Ok(ExtractMrcDecodedOutcome::Unsupported {
                reason: "unsupported-dimensions",
            });
        }
    };
    if has_embedded_opacity(document, &bg_stream.dict)
        || bg_stream.dict.has(b"SMask")
        || bg_stream.dict.has(b"Mask")
    {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "jpx-alpha",
        });
    }
    let bg_components = match validate_i3_device_color_space(document, &bg_stream.dict, bg_scope) {
        Ok(c) => c,
        Err(reason) => return Ok(ExtractMrcDecodedOutcome::Unsupported { reason }),
    };
    let Some(bg_raw_filters) = image_filters(document, &bg_stream.dict) else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-filter",
        });
    };
    if bg_raw_filters.len() > 1 && bg_raw_filters.iter().any(|&f| f == b"JPXDecode") {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "transport-wrapped-jpx",
        });
    }
    if let Err(reason) =
        validate_i3_decode_parms_structure(document, &bg_stream.dict, &bg_raw_filters)
    {
        return Ok(ExtractMrcDecodedOutcome::Unsupported { reason });
    }
    let bg_transport_count = bg_raw_filters
        .iter()
        .take_while(|name| canonical_transport_filter(name).is_some())
        .count();
    if bg_transport_count > MAX_TRANSPORT_FILTER_STAGES {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-filter",
        });
    }
    let bg_codec_filters = &bg_raw_filters[bg_transport_count..];
    let bg_is_jpx = matches!(bg_codec_filters, [b"JPXDecode"]);
    if !matches!(
        bg_codec_filters,
        [] | [b"DCTDecode" | b"DCT"] | [b"JPXDecode"]
    ) {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-filter",
        });
    }
    let (_, bg_bpc) = image_bits(document, &bg_stream.dict, 8);
    if !bg_is_jpx && bg_bpc != 8 {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-bit-depth",
        });
    }
    let Some(bg_inverted) = decode_polarity(document, &bg_stream.dict, usize::from(bg_components))
    else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-decode",
        });
    };
    if bg_inverted && bg_components == 3 {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "unsupported-decode",
        });
    }
    if bg_is_jpx {
        let bg_header_bytes = pdf.raw_stream_prefix(bg_id, JPX_HEADER_PROBE_BYTES)?;
        if let Err(reason) = validate_jpx_header(&bg_header_bytes, bg_w, bg_h, bg_components) {
            return Ok(ExtractMrcDecodedOutcome::Unsupported { reason });
        }
    }

    // 4. Checked u64 pre-allocation admission for the requested layer.
    let (
        target_w,
        target_h,
        target_channels,
        target_compressed_len,
        target_transport,
        target_codec,
    ) = match request.layer {
        MrcLayerRole::Foreground => (
            fg_w,
            fg_h,
            fg_components,
            fg_range_len,
            0usize,
            Some(b"JPXDecode".as_slice()),
        ),
        MrcLayerRole::SelectionMask => (
            mask_w,
            mask_h,
            1u8,
            pdf.stream_range(mask_id)
                .map(|(_, _, l)| l)
                .unwrap_or(mask_stream.content.len() as u64),
            mask_transport_count,
            mask_codec_filters.first().copied(),
        ),
        MrcLayerRole::Background => (
            bg_w,
            bg_h,
            bg_components,
            pdf.stream_range(bg_id)
                .map(|(_, _, l)| l)
                .unwrap_or(bg_stream.content.len() as u64),
            bg_transport_count,
            bg_codec_filters.first().copied(),
        ),
    };
    let Some(target_pixels) = u64::from(target_w).checked_mul(u64::from(target_h)) else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "pixel-budget-exceeded",
        });
    };
    if target_pixels > max_pixels {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "pixel-budget-exceeded",
        });
    }
    if request.layer != MrcLayerRole::Foreground
        && target_compressed_len > MAX_DECOMPRESSED_PDF_STREAM_BYTES as u64
    {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "memory-budget-exceeded",
        });
    }
    let Some(estimated_memory_bytes) = estimate_i3_memory_bytes(
        request.layer,
        target_w,
        target_h,
        target_channels,
        target_compressed_len,
        target_transport,
        target_codec,
        request.background_format,
        request.selection_mask_format,
    ) else {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "memory-budget-exceeded",
        });
    };
    if estimated_memory_bytes > max_memory_bytes {
        return Ok(ExtractMrcDecodedOutcome::Unsupported {
            reason: "memory-budget-exceeded",
        });
    }

    let bg_dpi = background.x_ppi.min(background.y_ppi);
    let fg_dpi = foreground.map_or(selection_dpi, |fg| fg.x_ppi.min(fg.y_ppi));
    let physical_scale = if user_unit.is_finite() && user_unit > 0.0 {
        1.0 / user_unit
    } else {
        1.0
    };
    let source_decode_polarity = if mask_inverted { "inverted" } else { "default" };

    // 5. Decode / copy ONLY the requested stream and stream directly into `output`.
    match request.layer {
        MrcLayerRole::Foreground => {
            let fg_id = fg_id.ok_or_else(|| {
                domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Stencil MRC page has no separate foreground stream",
                )
            })?;
            let copied = pdf.copy_stream_range(fg_id, output)?;
            if copied != fg_range_len {
                return Err(domain_error(
                    NativeErrorCode::Io,
                    "Copied MRC foreground JP2 byte count did not match stream length",
                ));
            }
            Ok(ExtractMrcDecodedOutcome::Extracted(
                ExtractMrcDecodedLayerReceipt {
                    page_number: request.page_number,
                    layer: MrcLayerRole::Foreground,
                    format: "jp2",
                    object_number: fg_id.0,
                    generation_number: fg_id.1,
                    parent_object_number: None,
                    parent_generation_number: None,
                    width_px: fg_w,
                    height_px: fg_h,
                    bits_per_component: 8,
                    channels: fg_components,
                    dpi: fg_dpi,
                    physical_dpi: fg_dpi as f64 * physical_scale,
                    user_unit,
                    background_dpi: bg_dpi,
                    background_physical_dpi: bg_dpi as f64 * physical_scale,
                    background_width_px: bg_w,
                    background_height_px: bg_h,
                    foreground_dpi: fg_dpi,
                    foreground_physical_dpi: fg_dpi as f64 * physical_scale,
                    foreground_width_px: fg_w,
                    foreground_height_px: fg_h,
                    selection_mask_decode: "default",
                    source_decode_polarity,
                    sample_compatibility: SampleCompatibility::Exact,
                    byte_length: copied,
                    estimated_memory_bytes,
                },
            ))
        }
        MrcLayerRole::SelectionMask => {
            let mut compatibility = SampleCompatibility::Exact;
            let samples = match image_samples_read(
                document,
                mask_stream,
                Some(mask_id),
                1,
                1,
                max_pixels,
                &mut compatibility,
                false,
                &|id, stream, max_bytes| pdf.with_bytes(id, stream, max_bytes),
            ) {
                Ok(Some(samples)) => samples,
                Ok(None) => {
                    return Ok(ExtractMrcDecodedOutcome::Unsupported {
                        reason: "unsupported-mask-stream",
                    });
                }
                Err(error) => {
                    return Ok(ExtractMrcDecodedOutcome::Failed {
                        code: "decode-failed",
                        message: error.to_string(),
                    });
                }
            };
            let stride = (mask_w as usize).div_ceil(8);
            let mut counting = CountingWriter {
                inner: std::io::BufWriter::with_capacity(1 << 18, output),
                bytes: 0,
            };
            let bits_per_component = match request.selection_mask_format {
                MrcSelectionMaskFormat::Png => {
                    let mut encoder = png::Encoder::new(&mut counting, mask_w, mask_h);
                    encoder.set_color(png::ColorType::Grayscale);
                    encoder.set_depth(png::BitDepth::Eight);
                    encoder.set_compression(png::Compression::Fast);
                    let mut png_writer = encoder.write_header().map_err(|e| {
                        domain_error(NativeErrorCode::Io, format!("PNG header failed: {e}"))
                    })?;
                    let mut stream_writer = png_writer.stream_writer().map_err(|e| {
                        domain_error(
                            NativeErrorCode::Io,
                            format!("PNG stream writer failed: {e}"),
                        )
                    })?;
                    let mut row_buf = vec![0u8; mask_w as usize];
                    for packed_row in samples.data.chunks_exact(stride).take(mask_h as usize) {
                        for (x, pixel) in row_buf.iter_mut().enumerate() {
                            let bit = (packed_row[x / 8] & (0x80 >> (x % 8))) != 0;
                            let paints_ink = if is_stencil {
                                bit == mask_inverted
                            } else {
                                bit != mask_inverted
                            };
                            *pixel = if paints_ink { 255 } else { 0 };
                        }
                        stream_writer
                            .write_all(&row_buf)
                            .map_err(crate::io_domain_error)?;
                    }
                    stream_writer.finish().map_err(|e| {
                        domain_error(NativeErrorCode::Io, format!("PNG finish failed: {e}"))
                    })?;
                    8
                }
                MrcSelectionMaskFormat::Pbm => {
                    // Standard Netpbm P4 encodes white (255, selected ink) as bit 0
                    // and black (0, unselected background) as bit 1.
                    let header = format!("P4\n{mask_w} {mask_h}\n");
                    counting
                        .write_all(header.as_bytes())
                        .map_err(crate::io_domain_error)?;
                    let invert_for_pbm = is_stencil == mask_inverted;
                    let tail_bits = (mask_w as usize) % 8;
                    let tail_mask = if tail_bits == 0 {
                        0xFFu8
                    } else {
                        u8::MAX << (8 - tail_bits)
                    };
                    if !invert_for_pbm && tail_bits == 0 {
                        counting
                            .write_all(&samples.data[..stride * mask_h as usize])
                            .map_err(crate::io_domain_error)?;
                    } else {
                        let mut row_buf = vec![0u8; stride];
                        for packed_row in samples.data.chunks_exact(stride).take(mask_h as usize) {
                            if invert_for_pbm {
                                for (dst, &src) in row_buf.iter_mut().zip(packed_row) {
                                    *dst = !src;
                                }
                            } else {
                                row_buf.copy_from_slice(packed_row);
                            }
                            if let Some(last) = row_buf.last_mut() {
                                *last &= tail_mask;
                            }
                            counting
                                .write_all(&row_buf)
                                .map_err(crate::io_domain_error)?;
                        }
                    }
                    1
                }
            };
            counting.flush().map_err(crate::io_domain_error)?;
            Ok(ExtractMrcDecodedOutcome::Extracted(
                ExtractMrcDecodedLayerReceipt {
                    page_number: request.page_number,
                    layer: MrcLayerRole::SelectionMask,
                    format: request.selection_mask_format.as_str(),
                    object_number: mask_id.0,
                    generation_number: mask_id.1,
                    parent_object_number: fg_id.map(|id| id.0),
                    parent_generation_number: fg_id.map(|id| id.1),
                    width_px: mask_w,
                    height_px: mask_h,
                    bits_per_component,
                    channels: 1,
                    dpi: selection_dpi,
                    physical_dpi: selection_dpi as f64 * physical_scale,
                    user_unit,
                    background_dpi: bg_dpi,
                    background_physical_dpi: bg_dpi as f64 * physical_scale,
                    background_width_px: bg_w,
                    background_height_px: bg_h,
                    foreground_dpi: fg_dpi,
                    foreground_physical_dpi: fg_dpi as f64 * physical_scale,
                    foreground_width_px: fg_w,
                    foreground_height_px: fg_h,
                    selection_mask_decode: "default",
                    source_decode_polarity,
                    sample_compatibility: compatibility,
                    byte_length: counting.bytes,
                    estimated_memory_bytes,
                },
            ))
        }
        MrcLayerRole::Background => {
            let mut compatibility = SampleCompatibility::Exact;
            let mut samples = match image_samples_read(
                document,
                bg_stream,
                Some(bg_id),
                usize::from(bg_components),
                8,
                max_pixels,
                &mut compatibility,
                true,
                &|id, stream, max_bytes| pdf.with_bytes(id, stream, max_bytes),
            ) {
                Ok(Some(samples)) => samples,
                Ok(None) => {
                    return Ok(ExtractMrcDecodedOutcome::Unsupported {
                        reason: "unsupported-background-stream",
                    });
                }
                Err(error) => {
                    return Ok(ExtractMrcDecodedOutcome::Failed {
                        code: "decode-failed",
                        message: error.to_string(),
                    });
                }
            };
            if bg_inverted && bg_components == 1 {
                for sample in &mut samples.data {
                    *sample = 255 - *sample;
                }
            }
            let mut counting = CountingWriter {
                inner: std::io::BufWriter::with_capacity(1 << 18, output),
                bytes: 0,
            };
            let out_channels = match request.background_format {
                MrcBackgroundFormat::Png => {
                    let mut encoder = png::Encoder::new(&mut counting, bg_w, bg_h);
                    encoder.set_color(if bg_components == 1 {
                        png::ColorType::Grayscale
                    } else {
                        png::ColorType::Rgb
                    });
                    encoder.set_depth(png::BitDepth::Eight);
                    encoder.set_compression(png::Compression::Fast);
                    let mut png_writer = encoder.write_header().map_err(|e| {
                        domain_error(NativeErrorCode::Io, format!("PNG header failed: {e}"))
                    })?;
                    let mut stream_writer = png_writer.stream_writer().map_err(|e| {
                        domain_error(
                            NativeErrorCode::Io,
                            format!("PNG stream writer failed: {e}"),
                        )
                    })?;
                    let row_bytes = (bg_w as usize) * usize::from(bg_components);
                    for row in samples.data.chunks_exact(row_bytes).take(bg_h as usize) {
                        stream_writer
                            .write_all(row)
                            .map_err(crate::io_domain_error)?;
                    }
                    stream_writer.finish().map_err(|e| {
                        domain_error(NativeErrorCode::Io, format!("PNG finish failed: {e}"))
                    })?;
                    bg_components
                }
                MrcBackgroundFormat::Ppm => {
                    let header = format!("P6\n{bg_w} {bg_h}\n255\n");
                    counting
                        .write_all(header.as_bytes())
                        .map_err(crate::io_domain_error)?;
                    if bg_components == 3 {
                        for chunk in samples.data.chunks(1 << 20) {
                            counting.write_all(chunk).map_err(crate::io_domain_error)?;
                        }
                    } else {
                        let mut rgb_row = vec![0u8; (bg_w as usize) * 3];
                        for gray_row in samples.data.chunks_exact(bg_w as usize).take(bg_h as usize)
                        {
                            for (x, &g) in gray_row.iter().enumerate() {
                                rgb_row[x * 3] = g;
                                rgb_row[x * 3 + 1] = g;
                                rgb_row[x * 3 + 2] = g;
                            }
                            counting
                                .write_all(&rgb_row)
                                .map_err(crate::io_domain_error)?;
                        }
                    }
                    3
                }
            };
            counting.flush().map_err(crate::io_domain_error)?;
            Ok(ExtractMrcDecodedOutcome::Extracted(
                ExtractMrcDecodedLayerReceipt {
                    page_number: request.page_number,
                    layer: MrcLayerRole::Background,
                    format: request.background_format.as_str(),
                    object_number: bg_id.0,
                    generation_number: bg_id.1,
                    parent_object_number: None,
                    parent_generation_number: None,
                    width_px: bg_w,
                    height_px: bg_h,
                    bits_per_component: 8,
                    channels: out_channels,
                    dpi: bg_dpi,
                    physical_dpi: bg_dpi as f64 * physical_scale,
                    user_unit,
                    background_dpi: bg_dpi,
                    background_physical_dpi: bg_dpi as f64 * physical_scale,
                    background_width_px: bg_w,
                    background_height_px: bg_h,
                    foreground_dpi: fg_dpi,
                    foreground_physical_dpi: fg_dpi as f64 * physical_scale,
                    foreground_width_px: fg_w,
                    foreground_height_px: fg_h,
                    selection_mask_decode: "default",
                    source_decode_polarity,
                    sample_compatibility: compatibility,
                    byte_length: counting.bytes,
                    estimated_memory_bytes,
                },
            ))
        }
    }
}

/// One-shot range-backed Operation 48 entry point.
#[cfg(test)]
pub(crate) fn extract_mrc_decoded_source<S: ByteSource>(
    source: S,
    len: u64,
    request_json: &[u8],
    output: &mut impl Write,
) -> Result<ExtractMrcDecodedOutcome> {
    let mut session = ScanCleanupSourceSession::open(source, len)?;
    extract_mrc_decoded_session(&mut session, request_json, output)
}

// Exact scan export.
const EXACT_SCAN_MAX_PACKED_PIXELS: u64 = 512_000_000;
const EXACT_SCAN_MAX_PACKED_BYTES: u64 = 64 * 1024 * 1024;
/// Samples of one page behind lossless byte filters: colour at 16 bits on A4 at 600 dpi fits.
const EXACT_SCAN_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Samples of one page that is written row by row. Only its output is held, so this
/// takes no more memory than a held page of `EXACT_SCAN_MAX_BYTES` and its output.
const EXACT_SCAN_MAX_ROW_BYTES: u64 = 2 * EXACT_SCAN_MAX_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExactScanCodec {
    Transport,
    G4,
    Jbig2,
    Dct { color_transform: Option<i64> },
}

/// How the samples of an admitted scan reach the writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExactScanRead {
    /// Decoded as one page.
    Page,
    /// Decoded and written row by row: the page is too large to hold.
    Rows,
    /// Too large to hold, and it has to be turned: held with 8 bits per color.
    EightBits,
}

/// Metadata-only proof of one opaque image covering the exact visible page.
/// Its private fields are revalidated against the same immutable source before decode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExactScanPlan {
    id: ObjectId,
    source_width: u32,
    source_height: u32,
    width: u32,
    height: u32,
    pub dpi_x: f64,
    pub dpi_y: f64,
    components: u8,
    bits: u8,
    orientation: u8,
    inverted: bool,
    codec: ExactScanCodec,
    encoded_len: u64,
    read: ExactScanRead,
}

impl ExactScanPlan {
    /// The scan is written row by row, by `stream_exact_scan`.
    pub fn by_rows(&self) -> bool {
        self.read == ExactScanRead::Rows
    }

    /// The output has 8 bits per color where the scan has more.
    pub fn reduced_to_eight_bits(&self) -> bool {
        self.read == ExactScanRead::EightBits
    }

    fn raster(&self, bits_per_component: u8, data: Vec<u8>) -> ExactScanRaster {
        ExactScanRaster {
            width: self.width,
            height: self.height,
            dpi_x: self.dpi_x,
            dpi_y: self.dpi_y,
            bits_per_component,
            components: self.components,
            data,
        }
    }
}

/// The upright pixel grid of the one picture that fills the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanGrid {
    pub width: u32,
    pub height: u32,
    pub dpi_x: f64,
    pub dpi_y: f64,
}

/// How a page that is one opaque picture keeps its pixels on export.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScanExport {
    /// The stored samples are the output samples.
    Samples(ExactScanPlan),
    /// Colour management, a palette, ink or a codec this path cannot copy:
    /// render the page on the picture's own grid instead.
    Grid(ScanGrid),
    /// The stored samples could be the output samples, but the picture is above
    /// a fixed limit of this path. Drawing it gives at most 8 bits.
    TooLarge { grid: ScanGrid, bits: u8 },
}

/// Physically oriented top-down source samples, one-is-white for packed gray.
/// Packed rows have zero padding bits; sixteen-bit samples remain PDF big-endian.
pub struct ExactScanRaster {
    pub width: u32,
    pub height: u32,
    pub dpi_x: f64,
    pub dpi_y: f64,
    pub bits_per_component: u8,
    pub components: u8,
    pub data: Vec<u8>,
}

/// The image stream after its lossless byte filters: plain samples, or the data
/// of the picture codec that comes last.
fn exact_scan_payload<'a>(
    document: &Document,
    dictionary: &Dictionary,
    bytes: &'a [u8],
    max_bytes: usize,
) -> Result<Cow<'a, [u8]>> {
    let filters = image_filters(document, dictionary).ok_or("Image filters are not readable")?;
    let params = image_stage_params(document, dictionary, filters.len())
        .ok_or("Image filter parameters are not readable")?;
    let stages = filters
        .iter()
        .take_while(|name| lossless_byte_filter(name).is_some())
        .count();
    decode_transport_stages(
        document,
        bytes,
        &filters[..stages],
        &params[..stages],
        max_bytes,
    )
}

fn exact_scan_codec(
    document: &Document,
    dictionary: &Dictionary,
    width: u32,
    height: u32,
    components: u8,
    bits: u8,
) -> Option<ExactScanCodec> {
    for key in [b"Filter".as_slice(), b"F", b"DecodeParms", b"DP"] {
        if let Ok(raw) = dictionary.get(key) {
            document.resolved(raw).ok()?;
        }
    }
    let filters = image_filters(document, dictionary)?;
    let stage_params = image_stage_params(document, dictionary, filters.len())?;
    let stages = filters
        .iter()
        .take_while(|name| lossless_byte_filter(name).is_some())
        .count();
    if stages > MAX_TRANSPORT_FILTER_STAGES {
        return None;
    }
    let number = |params: Option<&Dictionary>, key: &[u8], default: i64| -> Option<i64> {
        match params.and_then(|p| p.get(key).ok()) {
            None => Some(default),
            Some(raw) => document.resolved(raw).ok()?.as_i64().ok(),
        }
    };
    for (index, (filter, &params)) in filters[..stages].iter().zip(&stage_params).enumerate() {
        if params.is_some_and(|p| resolve_decode_parms(document, p).is_none()) {
            return None;
        }
        if !matches!(
            lossless_byte_filter(filter),
            Some(b"FlateDecode" | b"LZWDecode")
        ) {
            continue;
        }
        let predictor = number(params, b"Predictor", 1)?;
        // Only the stage that yields the samples may predict them, row by row.
        let samples = index + 1 == filters.len();
        if !(matches!(number(params, b"EarlyChange", 1)?, 0 | 1)
            && (predictor == 1
                || samples
                    && matches!(predictor, 2 | 10..=15)
                    && number(params, b"Columns", 1)? == i64::from(width)
                    && number(params, b"Colors", 1)? == i64::from(components)
                    && number(params, b"BitsPerComponent", 8)? == i64::from(bits)))
        {
            return None;
        }
    }
    if stages == filters.len() {
        return Some(ExactScanCodec::Transport);
    }
    // The picture codecs are read by the shared decoder, which knows fewer filters.
    if filters[..stages]
        .iter()
        .any(|name| canonical_transport_filter(name).is_none())
    {
        return None;
    }
    let params = stage_params[stages];
    let integer = |key: &[u8], default: i64| number(params, key, default);
    match &filters[stages..] {
        [b"CCITTFaxDecode" | b"CCF"] if bits == 1 && components == 1 => {
            let rows = integer(b"Rows", 0)?;
            let aligned = match params.and_then(|p| p.get(b"EncodedByteAlign").ok()) {
                None => false,
                Some(raw) => document.resolved(raw).ok()?.as_bool().ok()?,
            };
            if let Some(raw) = params.and_then(|p| p.get(b"BlackIs1").ok()) {
                document.resolved(raw).ok()?.as_bool().ok()?;
            }
            (integer(b"K", 0)? < 0
                && integer(b"Columns", 1728)? == i64::from(width)
                && (rows == 0 || rows == i64::from(height))
                && !aligned)
                .then_some(ExactScanCodec::G4)
        }
        [b"JBIG2Decode"] if bits == 1 && components == 1 => (!params
            .is_some_and(|params| dict_has_or_unresolved_jbig2_globals(document, params)))
        .then_some(ExactScanCodec::Jbig2),
        [b"DCTDecode" | b"DCT"] if bits == 8 => {
            let color_transform = match params.and_then(|p| p.get(b"ColorTransform").ok()) {
                None => None,
                Some(raw) => match document.resolved(raw).ok()? {
                    Object::Null => None,
                    obj => Some(obj.as_i64().ok()?),
                },
            };
            Some(ExactScanCodec::Dct { color_transform })
        }
        _ => None,
    }
}

/// Classify the exact signed right-angle mapping of source corner coordinates
/// onto the displayed page. Every corner must reach a distinct page corner.
/// Producers round coordinates to a few decimals, so a quarter of a source
/// pixel is allowed: no pixel is hidden and no paper shows.
fn exact_scan_orientation(
    matrix: Matrix,
    rect: [f64; 4],
    rotation: i64,
    width: u32,
    height: u32,
) -> Option<u8> {
    let [left, bottom, right, top] = rect;
    let (w, h) = (right - left, top - bottom);
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let tolerance = 0.25 / f64::from(width.max(height));
    let bit = |value: f64| -> Option<u8> {
        if value.abs() <= tolerance {
            Some(0)
        } else if (value - 1.0).abs() <= tolerance {
            Some(1)
        } else {
            None
        }
    };
    let mut corners = [(0, 0); 4];
    for (index, (x, y)) in [(0., 1.), (1., 1.), (0., 0.), (1., 0.)]
        .into_iter()
        .enumerate()
    {
        let (x, y) = matrix.transform(x, y);
        let (u, v) = match rotation {
            0 => ((x - left) / w, (top - y) / h),
            90 => ((y - bottom) / h, (x - left) / w),
            180 => ((right - x) / w, (y - bottom) / h),
            270 => ((top - y) / h, (right - x) / w),
            _ => return None,
        };
        corners[index] = (bit(u)?, bit(v)?);
    }
    Some(match corners {
        [(0, 0), (1, 0), (0, 1), (1, 1)] => 1,
        [(1, 0), (0, 0), (1, 1), (0, 1)] => 2,
        [(1, 1), (0, 1), (1, 0), (0, 0)] => 3,
        [(0, 1), (1, 1), (0, 0), (1, 0)] => 4,
        [(0, 0), (0, 1), (1, 0), (1, 1)] => 5,
        [(1, 0), (1, 1), (0, 0), (0, 1)] => 6,
        [(1, 1), (1, 0), (0, 1), (0, 0)] => 7,
        [(0, 1), (0, 0), (1, 1), (1, 0)] => 8,
        _ => return None,
    })
}

fn exact_scan_stride(width: u32, components: u8, bits: u8) -> Option<usize> {
    usize::try_from(
        u64::from(width)
            .checked_mul(u64::from(components))?
            .checked_mul(u64::from(bits))?
            .div_ceil(8),
    )
    .ok()
}

fn exact_scan_size(width: u32, height: u32, components: u8, bits: u8) -> Option<u64> {
    (exact_scan_stride(width, components, bits)? as u64).checked_mul(u64::from(height))
}

fn exact_scan_plan_from_page<S: ByteSource>(
    source: &crate::SourcePdf<S>,
    page_id: ObjectId,
    max_pixels: u64,
    inspect_codec: bool,
) -> Result<Option<ScanExport>> {
    let document = &source.document;
    let Ok(page) = document.get_dictionary(page_id) else {
        return Ok(None);
    };
    // Unknown annotation/group state is not proof that no extra visible paint exists.
    if let Ok(raw) = page.get(b"Annots") {
        if !matches!(document.resolved(raw), Ok(Object::Null))
            && !matches!(document.resolved(raw),Ok(Object::Array(items)) if items.is_empty())
        {
            return Ok(None);
        }
    }
    // Both may change colours, neither moves a pixel.
    let managed = page
        .get(b"Group")
        .is_ok_and(|raw| !matches!(document.resolved(raw), Ok(Object::Null)))
        || catalog_has_non_device_output_intent(document);
    let view = resolve_page_view(source, page_id)?;
    let rect = [view.x1, view.y1, view.x2, view.y2].map(written_real);
    let unit = written_real(crate::resolve_page_user_unit(source, page_id)?);
    let rotation = resolve_page_rotation_with_ancestors(source, page_id, None)?.rem_euclid(360);
    if !unit.is_finite() || unit <= 0.0 {
        return Ok(None);
    }
    let Ok((direct_resources, resource_ids)) = document.get_page_resources(page_id) else {
        return Ok(None);
    };
    let Some(resources) = direct_resources.or_else(|| {
        resource_ids
            .first()
            .and_then(|id| document.get_dictionary(*id).ok())
    }) else {
        return Ok(None);
    };
    let scope = resource_scope(document, std::iter::once(resources));
    if scope.color_spaces_unestablished {
        return Ok(None);
    }
    let states = ext_g_states(document, &[resources]);
    let content_bytes = match crate::page_content_read_with_limit(
        document,
        page_id,
        MAX_DECOMPRESSED_PDF_STREAM_BYTES,
        |id, stream, max_bytes| source.with_bytes(id, stream, max_bytes),
    ) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(None),
    };
    let (content, inline_images) =
        match crate::content_parse::parse_complete_content_with_inline_images(&content_bytes) {
            Ok((Ok(content), inline_images)) => (content, inline_images),
            _ => return Ok(None),
        };
    if !inline_images.is_empty() {
        return Ok(None);
    }
    // Same paint-state, CTM and clipping helpers used by scan_paint_program.
    // The exact-export subset accepts no painted text/vector/stencil/second image.
    let mut state = PaintState::default();
    let mut stack: Vec<(PaintState, bool)> = Vec::new();
    let mut font_known = false;
    let mut text = false;
    let mut marked = 0usize;
    let mut path_empty = true;
    let mut image = None;
    let mut ops = content.operations.iter();
    while let Some(operation) = ops.next() {
        let operands = &operation.operands;
        match operation.operator.as_str() {
            "q" if stack.len() < MAX_GRAPHICS_STATE_DEPTH => {
                stack.push((PaintState { ..state }, font_known))
            }
            "Q" => match stack.pop() {
                Some((saved, font)) => {
                    state = saved;
                    font_known = font;
                }
                None => return Ok(None),
            },
            "cm" => {
                let Some(matrix) = read_matrix_values(operands, None) else {
                    return Ok(None);
                };
                state.ctm = matrix.concat_onto(state.ctm);
            }
            "gs" => {
                let Some(name) = operands.first().and_then(|value| value.as_name().ok()) else {
                    return Ok(None);
                };
                if !states.get(name).is_some_and(|dictionary| {
                    dictionary
                        .iter()
                        .all(|(_, value)| document.resolved(value).is_ok())
                        && !dictionary.has(b"Font")
                        && normal_opaque_state(document, dictionary)
                }) {
                    return Ok(None);
                }
            }
            "re" if path_empty
                && matches!(ops.as_slice(),[clip,end,..] if matches!(clip.operator.as_str(),"W"|"W*")&&end.operator=="n")
                && rect_covers_page(operands, state.ctm, rect) =>
            {
                let _ = ops.nth(1);
            }
            "m" | "l" | "c" | "v" | "y" | "h" | "re" => path_empty = false,
            "n" => path_empty = true,
            "BT" if !text => text = true,
            "ET" if text => text = false,
            "Tr" if text => {
                let Some(mode) = operands.first().and_then(|v| v.as_i64().ok()) else {
                    return Ok(None);
                };
                if !(0..=3).contains(&mode) {
                    return Ok(None);
                }
                state.text_render_mode = mode;
            }
            "Tf" if text => {
                let Some(name) = operands.first().and_then(|value| value.as_name().ok()) else {
                    return Ok(None);
                };
                let Some(fonts) = resources
                    .get(b"Font")
                    .ok()
                    .and_then(|v| resolved_dictionary(document, v))
                else {
                    return Ok(None);
                };
                let Some(font) = fonts
                    .get(name)
                    .ok()
                    .and_then(|v| resolved_dictionary(document, v))
                else {
                    return Ok(None);
                };
                font_known = matches!(
                    dictionary_value(document, font, &[b"Subtype"]).and_then(|v| v.as_name().ok()),
                    Some(b"Type0" | b"Type1" | b"MMType1" | b"TrueType")
                );
            }
            "Tc" | "Tw" | "Tz" | "TL" | "Ts" | "Td" | "TD" | "Tm" | "T*" if text => {}
            "Tj" | "TJ" | "'" | "\"" if text && font_known && state.text_render_mode == 3 => {}
            "BMC" | "BDC" if marked < MAX_MARKED_CONTENT_DEPTH => {
                let Some(tag) = operands.first().and_then(|v| v.as_name().ok()) else {
                    return Ok(None);
                };
                if tag == b"OC" {
                    return Ok(None);
                }
                marked += 1;
            }
            "EMC" if marked > 0 => marked -= 1,
            "w" | "J" | "j" | "M" | "d" | "ri" | "i" | "G" | "g" | "RG" | "rg" | "K" | "k"
            | "CS" | "cs" | "SC" | "SCN" | "sc" | "scn" => {}
            "Do" if !text && image.is_none() => {
                let Some(name) = operands.first().and_then(|v| v.as_name().ok()) else {
                    return Ok(None);
                };
                let Some(&object) = scope.xobjects.get(name) else {
                    return Ok(None);
                };
                let Some((Some(id), stream)) = resolve_stream_with_id(document, object) else {
                    return Ok(None);
                };
                if dictionary_value(document, &stream.dict, &[b"Subtype"])
                    .and_then(|v| v.as_name().ok())
                    != Some(b"Image".as_slice())
                {
                    return Ok(None);
                }
                image = Some((id, stream, state.ctm));
            }
            _ => return Ok(None),
        }
    }
    if text || marked != 0 || !stack.is_empty() {
        return Ok(None);
    }
    let Some((id, stream, matrix)) = image else {
        return Ok(None);
    };
    let dict = &stream.dict;
    if dict.has(b"OC")
        || dict.has(b"Mask")
        || dict.has(b"SMask")
        || dict.has(b"Alternates")
        || has_embedded_opacity(document, dict)
    {
        return Ok(None);
    }
    if dict.has(b"SMaskInData")
        && dictionary_value(document, dict, &[b"SMaskInData"]).and_then(|v| v.as_i64().ok())
            != Some(0)
    {
        return Ok(None);
    }
    let Some((source_width, source_height)) = image_dimensions(document, dict) else {
        return Ok(None);
    };
    let pixels = u64::from(source_width) * u64::from(source_height);
    let Some(orientation) =
        exact_scan_orientation(matrix, rect, rotation, source_width, source_height)
    else {
        return Ok(None);
    };
    let (width, height) = if orientation >= 5 {
        (source_height, source_width)
    } else {
        (source_width, source_height)
    };
    let (width_pts, height_pts) = if matches!(rotation, 90 | 270) {
        ((rect[3] - rect[1]) * unit, (rect[2] - rect[0]) * unit)
    } else {
        ((rect[2] - rect[0]) * unit, (rect[3] - rect[1]) * unit)
    };
    let (dpi_x, dpi_y) = (
        f64::from(width) * 72.0 / width_pts,
        f64::from(height) * 72.0 / height_pts,
    );
    if !dpi_x.is_finite() || !dpi_y.is_finite() || dpi_x <= 0.0 || dpi_y <= 0.0 {
        return Ok(None);
    }
    let size = ScanGrid {
        width,
        height,
        dpi_x,
        dpi_y,
    };
    let grid = Some(ScanExport::Grid(size));
    if managed {
        return Ok(grid);
    }
    for key in [
        b"ImageMask".as_slice(),
        b"IM",
        b"BitsPerComponent",
        b"BPC",
        b"Decode",
        b"D",
    ] {
        if let Ok(raw) = dict.get(key) {
            if document.resolved(raw).is_err() {
                return Ok(grid);
            }
        }
    }
    if (dict.has(b"ImageMask") || dict.has(b"IM"))
        && dictionary_value(document, dict, &[b"ImageMask", b"IM"]).and_then(|v| v.as_bool().ok())
            != Some(false)
    {
        return Ok(grid);
    }
    let Some(bits) = dictionary_value(document, dict, &[b"BitsPerComponent", b"BPC"])
        .and_then(|v| v.as_i64().ok())
    else {
        return Ok(grid);
    };
    let components = match dictionary_value(document, dict, &[b"ColorSpace", b"CS"])
        .and_then(|v| v.as_name().ok())
    {
        Some(b"DeviceGray" | b"G")
            if !has_default_color_space(document, &scope, b"DefaultGray", b"DeviceGray") =>
        {
            1
        }
        Some(b"DeviceRGB" | b"RGB")
            if !has_default_color_space(document, &scope, b"DefaultRGB", b"DeviceRGB") =>
        {
            3
        }
        _ => return Ok(grid),
    };
    if !(components == 1 && matches!(bits, 1 | 2 | 4 | 8 | 16)
        || components == 3 && matches!(bits, 8 | 16))
    {
        return Ok(grid);
    }
    let bits = bits as u8;
    let Some(inverted) = decode_polarity(document, dict, components as usize) else {
        return Ok(grid);
    };
    if inverted && components != 1 {
        return Ok(grid);
    }
    let Some(encoded_len) = source
        .stream_range(id)
        .map(|(_, _, len)| len)
        .or_else(|| in_memory_stream_length(Some(id), stream))
    else {
        return Ok(grid);
    };
    let Some(codec) = exact_scan_codec(
        document,
        dict,
        source_width,
        source_height,
        components,
        bits,
    ) else {
        return Ok(grid);
    };
    // Fixed limits only. The memory a job may use decides what runs side by
    // side, never whether a page keeps its samples: pages are read one by one.
    let (max_pixels_here, max_bytes) = match (bits, codec) {
        (1, _) => (EXACT_SCAN_MAX_PACKED_PIXELS, EXACT_SCAN_MAX_PACKED_BYTES),
        (_, ExactScanCodec::Transport) => (max_pixels, EXACT_SCAN_MAX_BYTES),
        _ => (max_pixels, MAX_DECOMPRESSED_PDF_STREAM_BYTES as u64),
    };
    // A PNG predictor stores one more byte in front of each row.
    let fits = |max_bytes: u64| {
        [(source_width, source_height), (width, height)]
            .into_iter()
            .all(|(width, height)| {
                exact_scan_stride(width, components, bits).is_some_and(|row| row <= 1024 * 1024)
                    && exact_scan_size(width, height, components, bits)
                        .is_some_and(|size| size + u64::from(height) <= max_bytes)
            })
    };
    let rows = || {
        bits >= 8
            && codec == ExactScanCodec::Transport
            && fits(EXACT_SCAN_MAX_ROW_BYTES)
            && image_filters(document, dict)
                .is_some_and(|filters| matches!(filters[..], [] | [b"FlateDecode" | b"Fl"]))
    };
    let read = if pixels > max_pixels_here {
        None
    } else if encoded_len <= max_bytes && fits(max_bytes) {
        Some(ExactScanRead::Page)
    } else if !rows() {
        None
    } else if orientation == 1 {
        Some(ExactScanRead::Rows)
    } else {
        (bits == 16).then_some(ExactScanRead::EightBits)
    };
    let Some(read) = read else {
        return Ok(Some(ScanExport::TooLarge { grid: size, bits }));
    };
    if inspect_codec && matches!(codec, ExactScanCodec::Jbig2 | ExactScanCodec::Dct { .. }) {
        let loaded = source
            .with_bytes(id, stream, MAX_DECOMPRESSED_PDF_STREAM_BYTES)
            .map_err(|error| format!("Exact scan image could not be read: {error}"))?;
        let Ok(payload) = exact_scan_payload(
            document,
            dict,
            &loaded.content,
            MAX_DECOMPRESSED_PDF_STREAM_BYTES,
        ) else {
            return Ok(grid);
        };
        let bytes = payload.as_ref();
        use evb_image_codecs::pdf_image_samples::{
            dct_source_admitted, jbig2_generic_source_admitted, jpeg_adobe_app14_color_transform,
        };
        let admitted = match codec {
            ExactScanCodec::Jbig2 => jbig2_generic_source_admitted(
                bytes,
                source_width,
                source_height,
                EXACT_SCAN_MAX_PACKED_PIXELS,
            )?,
            ExactScanCodec::Dct { color_transform } => {
                let transform =
                    if components == 3 && jpeg_adobe_app14_color_transform(bytes).is_none() {
                        color_transform
                    } else {
                        None
                    };
                dct_source_admitted(
                    bytes,
                    source_width,
                    source_height,
                    components,
                    transform,
                    max_pixels,
                )?
            }
            _ => unreachable!(),
        };
        if !admitted {
            return Ok(grid);
        }
    }
    Ok(Some(ScanExport::Samples(ExactScanPlan {
        id,
        source_width,
        source_height,
        width,
        height,
        dpi_x,
        dpi_y,
        components,
        bits,
        orientation,
        inverted,
        codec,
        encoded_len,
        read,
    })))
}

/// Proves only pages that are one picture; every other geometry/paint program
/// remains on the page renderer. No image samples are decoded here.
pub fn plan_exact_scan<S: ByteSource>(
    session: &mut evb_pdf_reader::pdf_source::viewer::ViewerSourceSession<S>,
    page: u32,
    max_pixels: u64,
) -> Result<Option<ScanExport>> {
    use evb_pdf_reader::pdf_source::viewer::PageRead;
    let Ok((source, id)) = session.page(page, PageRead::Paint) else {
        return Ok(None);
    };
    exact_scan_plan_from_page(&source, id, max_pixels, true)
}

fn orient_exact_samples(
    mut samples: evb_image_codecs::pdf_image_samples::DecodedSamples,
    plan: ExactScanPlan,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    let source_stride = exact_scan_stride(plan.source_width, plan.components, plan.bits)
        .ok_or("Exact scan row overflow")?;
    let target_stride = exact_scan_stride(plan.width, plan.components, plan.bits)
        .ok_or("Exact scan row overflow")?;
    if (
        samples.width,
        samples.height,
        samples.components,
        samples.bits_per_component,
    ) != (
        plan.source_width,
        plan.source_height,
        plan.components,
        plan.bits,
    ) || samples.data.len()
        != source_stride
            .checked_mul(plan.source_height as usize)
            .ok_or("Exact scan byte overflow")?
    {
        return Err("Decoded scan samples do not match their source geometry".into());
    }
    let used =
        (u64::from(plan.source_width) * u64::from(plan.bits) * u64::from(plan.components)) % 8;
    for row in samples.data.chunks_exact_mut(source_stride) {
        cancel()?;
        if plan.inverted {
            row.iter_mut().for_each(|byte| *byte = !*byte);
        }
        if used != 0 {
            row[source_stride - 1] &= 0xffu8 << (8 - used);
        }
    }
    if plan.orientation == 1 {
        return Ok(samples.data);
    }
    let len = target_stride
        .checked_mul(plan.height as usize)
        .ok_or("Oriented scan byte overflow")?;
    let mut output = Vec::new();
    output.try_reserve_exact(len)?;
    output.resize(len, 0);
    let (sw, sh) = (plan.source_width as usize, plan.source_height as usize);
    let bits = plan.bits as usize;
    let pixel_bytes = bits * plan.components as usize / 8;
    for y in 0..plan.height as usize {
        cancel()?;
        for x in 0..plan.width as usize {
            let (sx, sy) = match plan.orientation {
                2 => (sw - 1 - x, y),
                3 => (sw - 1 - x, sh - 1 - y),
                4 => (x, sh - 1 - y),
                5 => (y, x),
                6 => (y, sh - 1 - x),
                7 => (sw - 1 - y, sh - 1 - x),
                8 => (sw - 1 - y, x),
                _ => unreachable!("admitted orientation"),
            };
            if bits < 8 {
                let src_bit = sx * bits;
                let src_shift = 8 - bits - src_bit % 8;
                let value = (samples.data[sy * source_stride + src_bit / 8] >> src_shift)
                    & ((1u8 << bits) - 1);
                let dst_bit = x * bits;
                output[y * target_stride + dst_bit / 8] |= value << (8 - bits - dst_bit % 8);
            } else {
                let from = sy * source_stride + sx * pixel_bytes;
                let to = y * target_stride + x * pixel_bytes;
                output[to..to + pixel_bytes]
                    .copy_from_slice(&samples.data[from..from + pixel_bytes]);
            }
        }
    }
    Ok(output)
}

/// Reads a byte range of the source without holding it.
struct SourceRange<'a, S> {
    bytes: &'a S,
    offset: u64,
    left: u64,
}

impl<S: ByteSource> Read for SourceRange<'_, S> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let take = self.left.min(buffer.len() as u64) as usize;
        self.bytes.read_at(self.offset, &mut buffer[..take])?;
        self.offset += take as u64;
        self.left -= take as u64;
        Ok(take)
    }
}

/// The upright, one-is-white samples of a scan, decoded one row at a time.
pub struct ExactScanRows<'a> {
    input: Box<dyn Read + 'a>,
    /// 1 for plain samples, 2 for TIFF differences, 10 to 15 for PNG rows.
    predictor: i64,
    components: usize,
    bits: u8,
    inverted: bool,
    row: Vec<u8>,
    previous: Vec<u8>,
}

impl<'a> ExactScanRows<'a> {
    fn open<S: ByteSource>(
        source: &'a crate::SourcePdf<S>,
        stream: &'a Stream,
        plan: ExactScanPlan,
    ) -> Result<Self> {
        let document = &source.document;
        let encoded: Box<dyn Read + 'a> = match source.stream_range(plan.id) {
            Some((bytes, offset, left)) if stream.content.is_empty() => {
                let range = SourceRange {
                    bytes,
                    offset,
                    left,
                };
                Box::new(std::io::BufReader::with_capacity(256 * 1024, range))
            }
            _ => Box::new(stream.content.as_slice()),
        };
        let filters =
            image_filters(document, &stream.dict).ok_or("Image filters are not readable")?;
        let params = image_stage_params(document, &stream.dict, filters.len())
            .ok_or("Image filter parameters are not readable")?;
        let predictor = match params.first().copied().flatten() {
            Some(params) => resolve_decode_parms(document, params)
                .ok_or("Image filter parameters are not readable")?
                .get(b"Predictor")
                .and_then(Object::as_i64)
                .unwrap_or(1),
            None => 1,
        };
        let stride = exact_scan_stride(plan.source_width, plan.components, plan.bits)
            .ok_or("Exact scan row overflow")?;
        Ok(Self {
            input: if filters.is_empty() {
                encoded
            } else {
                Box::new(flate2::read::ZlibDecoder::new(encoded))
            },
            predictor,
            components: plan.components.into(),
            bits: plan.bits,
            inverted: plan.inverted,
            row: vec![0; stride],
            previous: vec![0; stride],
        })
    }

    fn next_row(&mut self) -> std::io::Result<()> {
        use lopdf::filters::png::{decode_row, FilterType};
        std::mem::swap(&mut self.row, &mut self.previous);
        let sample = usize::from(self.bits / 8);
        let pixel = self.components * sample;
        match self.predictor {
            10..=15 => {
                let mut tag = [0];
                self.input.read_exact(&mut tag)?;
                self.input.read_exact(&mut self.row)?;
                let filter = FilterType::try_from(tag[0]).map_err(|()| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid PNG row filter")
                })?;
                decode_row(filter, pixel, &self.previous, &mut self.row);
            }
            2 => {
                self.input.read_exact(&mut self.row)?;
                for at in (pixel..self.row.len()).step_by(sample) {
                    if sample == 1 {
                        self.row[at] = self.row[at].wrapping_add(self.row[at - pixel]);
                    } else {
                        let value =
                            |at: usize| u16::from_be_bytes([self.row[at], self.row[at + 1]]);
                        let sum = value(at).wrapping_add(value(at - pixel));
                        self.row[at..at + 2].copy_from_slice(&sum.to_be_bytes());
                    }
                }
            }
            _ => self.input.read_exact(&mut self.row)?,
        }
        Ok(())
    }

    /// Fills `output`, whole rows, with the rows that follow.
    pub fn read_rows(&mut self, output: &mut [u8]) -> Result<()> {
        for target in output.chunks_exact_mut(self.row.len()) {
            self.next_row().map_err(|error| match error.kind() {
                std::io::ErrorKind::UnexpectedEof => domain_error(
                    NativeErrorCode::DamagedImage,
                    "image stream is shorter than its size",
                ),
                _ => domain_error(
                    NativeErrorCode::DamagedImage,
                    format!("image stream is not decodable: {error}"),
                ),
            })?;
            target.copy_from_slice(&self.row);
            if self.inverted {
                target.iter_mut().for_each(|byte| *byte = !*byte);
            }
        }
        Ok(())
    }
}

/// Hands the rows of a scan that is too large to hold to `write`. The raster it
/// gets has the geometry of the page and no data.
pub fn stream_exact_scan<S: ByteSource, T>(
    session: &mut evb_pdf_reader::pdf_source::viewer::ViewerSourceSession<S>,
    page: u32,
    plan: ExactScanPlan,
    max_pixels: u64,
    write: impl FnOnce(&ExactScanRaster, &mut ExactScanRows<'_>) -> Result<T>,
) -> Result<T> {
    use evb_pdf_reader::pdf_source::viewer::PageRead;
    let (source, id) = session.page(page, PageRead::Paint)?;
    if exact_scan_plan_from_page(&source, id, max_pixels, false)? != Some(ScanExport::Samples(plan))
    {
        return Err("Exact scan changed after source admission".into());
    }
    let stream = source.document.get_object(plan.id)?.as_stream()?;
    let mut rows = ExactScanRows::open(&source, stream, plan)?;
    write(&plan.raster(plan.bits, Vec::new()), &mut rows)
}

/// The samples of a sixteen-bit scan, rounded to 8 bits, in source order.
fn eight_bit_samples(
    mut rows: ExactScanRows<'_>,
    height: u32,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    data.try_reserve_exact(rows.row.len() / 2 * height as usize)?;
    let mut row = vec![0; rows.row.len()];
    for _ in 0..height {
        cancel()?;
        rows.read_rows(&mut row)?;
        data.extend(row.chunks_exact(2).map(|sample| {
            let value = u32::from(u16::from_be_bytes([sample[0], sample[1]]));
            ((value * 255 + 32_767) / 65_535) as u8
        }));
    }
    Ok(data)
}

/// Read only the proved XObject, preserve the existing source decoder's
/// samples, and rotate/reflect them physically without scaling.
pub fn read_exact_scan<S: ByteSource>(
    session: &mut evb_pdf_reader::pdf_source::viewer::ViewerSourceSession<S>,
    page: u32,
    plan: ExactScanPlan,
    max_pixels: u64,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<ExactScanRaster> {
    use evb_pdf_reader::pdf_source::viewer::PageRead;
    cancel()?;
    let (source, id) = session.page(page, PageRead::Paint)?;
    if exact_scan_plan_from_page(&source, id, max_pixels, false)? != Some(ScanExport::Samples(plan))
    {
        return Err("Exact scan changed after source admission".into());
    }
    let doc = &source.document;
    let stream = doc.get_object(plan.id)?.as_stream()?;
    let pixels = if plan.bits == 1 {
        EXACT_SCAN_MAX_PACKED_PIXELS
    } else {
        max_pixels
    };
    if plan.reduced_to_eight_bits() {
        let rows = ExactScanRows::open(&source, stream, plan)?;
        // The rows are one-is-white already.
        let plan = ExactScanPlan {
            bits: 8,
            inverted: false,
            ..plan
        };
        let samples = evb_image_codecs::pdf_image_samples::DecodedSamples {
            width: plan.source_width,
            height: plan.source_height,
            components: plan.components,
            bits_per_component: 8,
            data: eight_bit_samples(rows, plan.source_height, &mut cancel)?,
            matches_poppler: true,
        };
        let data = orient_exact_samples(samples, plan, &mut cancel)?;
        return Ok(plan.raster(8, data));
    }
    let mut compatibility = SampleCompatibility::Exact;
    let samples = if plan.codec == ExactScanCodec::Jbig2 {
        let loaded = source
            .with_bytes(plan.id, stream, MAX_DECOMPRESSED_PDF_STREAM_BYTES)
            .map_err(|error| format!("Exact scan image could not be read: {error}"))?;
        let payload = exact_scan_payload(
            doc,
            &stream.dict,
            &loaded.content,
            MAX_DECOMPRESSED_PDF_STREAM_BYTES,
        )?;
        evb_image_codecs::pdf_image_samples::decode_jbig2_generic(
            &payload,
            plan.source_width,
            plan.source_height,
            pixels,
        )?
    } else if plan.codec == ExactScanCodec::Transport {
        let max_bytes = usize::try_from(EXACT_SCAN_MAX_BYTES)?;
        let loaded = source
            .with_bytes(plan.id, stream, max_bytes)
            .map_err(|error| format!("Exact scan image could not be read: {error}"))?;
        let mut data =
            exact_scan_payload(doc, &stream.dict, &loaded.content, max_bytes)?.into_owned();
        let size = exact_scan_size(
            plan.source_width,
            plan.source_height,
            plan.components,
            plan.bits,
        )
        .ok_or("Exact scan byte overflow")?;
        let size = usize::try_from(size)?;
        if data.len() < size {
            return Err(domain_error(
                NativeErrorCode::DamagedImage,
                "image stream is shorter than its size",
            ));
        }
        data.truncate(size);
        evb_image_codecs::pdf_image_samples::DecodedSamples {
            width: plan.source_width,
            height: plan.source_height,
            components: plan.components,
            bits_per_component: plan.bits,
            data,
            matches_poppler: true,
        }
    } else {
        image_samples_read(
            doc,
            stream,
            Some(plan.id),
            plan.components as usize,
            plan.bits,
            pixels,
            &mut compatibility,
            false,
            &|id, stream, max_bytes| source.with_bytes(id, stream, max_bytes),
        )?
        .ok_or("Admitted exact scan codec could not decode its source samples")?
    };
    // DCT is the existing validated source decoder, not a Poppler parity claim.
    // Lossless formats must remain exact according to their shared codec.
    if !matches!(plan.codec, ExactScanCodec::Dct { .. }) && !samples.matches_poppler {
        return Err("Lossless scan codec did not provide exact samples".into());
    }
    let data = orient_exact_samples(samples, plan, &mut cancel)?;
    cancel()?;
    Ok(plan.raster(plan.bits, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Stream};

    use crate::page_sizes::{
        collect_page_sizes,
        tests::{create_test_document, create_test_document_with_pages},
    };

    #[test]
    fn inspects_the_pages_a_browser_asks_for_as_the_sidecar_records_them() {
        let mut document = create_test_document_with_pages(3);
        // The browser record is the sidecar record plus the facts desktop
        // reads from pdfimages and the annotation index.
        let sidecar = serde_json::Value::Array(
            serde_json::to_value(collect_page_sizes(&document).unwrap().pages)
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|page| {
                    let mut page = page.clone();
                    let record = page.as_object_mut().unwrap();
                    record.insert("rasterUses".into(), serde_json::json!([]));
                    record.insert("rasterInventoryComplete".into(), true.into());
                    record.insert("hasAnnotations".into(), false.into());
                    page
                })
                .collect(),
        );
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();

        let every_page: serde_json::Value =
            serde_json::from_slice(&inspect_scan_cleanup_pdf_bytes(&bytes, &[]).unwrap()).unwrap();
        assert_eq!(every_page["pageCount"], 3);
        assert_eq!(every_page["pages"], sidecar);

        let selected: serde_json::Value =
            serde_json::from_slice(&inspect_scan_cleanup_pdf_bytes(&bytes, &[3, 1]).unwrap())
                .unwrap();
        assert_eq!(selected["pageCount"], 3);
        assert_eq!(
            selected["pages"],
            serde_json::json!([sidecar[2], sidecar[0]])
        );
        assert!(inspect_scan_cleanup_pdf_bytes(&bytes, &[4]).is_err());
    }

    #[test]
    fn extract_mrc_decoded_session_supports_two_layer_stencil_polarity() {
        let build_pdf = |decode: Option<[i64; 2]>| -> Vec<u8> {
            let mut doc = lopdf::Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let bg_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 2,
                    "Height" => 2,
                    "BitsPerComponent" => 8,
                    "ColorSpace" => "DeviceRGB",
                },
                vec![250u8; 2 * 2 * 3],
            ));
            let mut mask_dict = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "ImageMask" => true,
                "Width" => 8,
                "Height" => 8,
                "BitsPerComponent" => 1,
            };
            if let Some([d0, d1]) = decode {
                mask_dict.set("Decode", vec![d0.into(), d1.into()]);
            }
            // Bit pattern per row: 1,0,1,0,0,0,0,0
            let mask_id = doc.add_object(Stream::new(mask_dict, vec![0b1010_0000u8; 8]));
            let content_id = doc.add_object(Stream::new(
                dictionary! {},
                b"q 72 0 0 72 0 0 cm /BG Do Q q 72 0 0 72 0 0 cm /MK Do Q".to_vec(),
            ));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! {
                        "BG" => bg_id,
                        "MK" => mask_id,
                    },
                },
                "Contents" => content_id,
            });
            doc.objects.insert(
                pages_id,
                lopdf::Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![page_id.into()],
                    "Count" => 1,
                }),
            );
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            bytes
        };

        let decode_gray8_png_to_packed = |png_bytes: &[u8], w: u32, h: u32| -> Vec<u8> {
            let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
            let mut reader = decoder.read_info().unwrap();
            let info = reader.info();
            assert_eq!((info.width, info.height), (w, h));
            assert_eq!(info.color_type, png::ColorType::Grayscale);
            assert_eq!(info.bit_depth, png::BitDepth::Eight);
            let mut pixels = vec![0u8; reader.output_buffer_size().unwrap()];
            let frame = reader.next_frame(&mut pixels).unwrap();
            let pixels = &pixels[..frame.buffer_size()];
            assert!(pixels.iter().all(|&p| p == 0 || p == 255));
            let stride = (w as usize).div_ceil(8);
            let mut packed = vec![0u8; stride * h as usize];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    if pixels[y * w as usize + x] == 255 {
                        packed[y * stride + x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
            packed
        };

        for (decode, expected_byte) in [
            (None, 0b0101_1111u8),         // default /Decode [0 1]: 0 paints ink
            (Some([0, 1]), 0b0101_1111u8), // explicit /Decode [0 1]: 0 paints ink
            (Some([1, 0]), 0b1010_0000u8), // inverted /Decode [1 0]: 1 paints ink
        ] {
            let pdf = build_pdf(decode);

            let req_mask = serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "layer": "selectionMask",
            }))
            .unwrap();
            let mut mask_out = Vec::new();
            match extract_mrc_decoded_source(
                pdf.as_slice(),
                pdf.len() as u64,
                &req_mask,
                &mut mask_out,
            )
            .unwrap()
            {
                ExtractMrcDecodedOutcome::Extracted(report) => {
                    assert_eq!(report.format, "png");
                    assert_eq!(report.width_px, 8);
                    assert_eq!(report.height_px, 8);
                    assert_eq!(report.background_width_px, 2);
                    assert_eq!(report.background_height_px, 2);
                    assert_eq!(
                        decode_gray8_png_to_packed(&mask_out, 8, 8),
                        vec![expected_byte; 8],
                        "unexpected selection mask bytes for decode={decode:?}"
                    );
                }
                other => panic!("expected Extracted selectionMask, got {other:?}"),
            }

            let req_mask_pbm = serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "layer": "selectionMask",
                "selectionMaskFormat": "pbm",
            }))
            .unwrap();
            let mut pbm_out = Vec::new();
            match extract_mrc_decoded_source(
                pdf.as_slice(),
                pdf.len() as u64,
                &req_mask_pbm,
                &mut pbm_out,
            )
            .unwrap()
            {
                ExtractMrcDecodedOutcome::Extracted(report) => {
                    assert_eq!(report.format, "pbm");
                    assert_eq!(report.bits_per_component, 1);
                    assert_eq!(report.width_px, 8);
                    assert_eq!(report.height_px, 8);
                    // Standard Netpbm P4 encodes white (255 = selected ink) as bit 0
                    // and black (0 = background) as bit 1, so P4 payload bits are !expected_byte.
                    assert_eq!(
                        pbm_out,
                        [b"P4\n8 8\n".as_slice(), &[!expected_byte; 8]].concat(),
                        "PBM selection mask polarity mismatch for decode={decode:?}"
                    );
                }
                other => panic!("expected Extracted PBM selectionMask, got {other:?}"),
            }

            let req_bg = serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "layer": "background",
            }))
            .unwrap();
            let mut bg_out = Vec::new();
            match extract_mrc_decoded_source(pdf.as_slice(), pdf.len() as u64, &req_bg, &mut bg_out)
                .unwrap()
            {
                ExtractMrcDecodedOutcome::Extracted(report) => {
                    assert_eq!(report.width_px, 2);
                    assert_eq!(report.height_px, 2);
                    assert!(!bg_out.is_empty());
                }
                other => panic!("expected Extracted background, got {other:?}"),
            }

            let req_fg = serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "layer": "foreground",
            }))
            .unwrap();
            let mut fg_out = Vec::new();
            match extract_mrc_decoded_source(pdf.as_slice(), pdf.len() as u64, &req_fg, &mut fg_out)
                .unwrap()
            {
                ExtractMrcDecodedOutcome::Unsupported { reason } => {
                    assert_eq!(reason, "no-mrc-foreground");
                }
                other => panic!("expected Unsupported foreground for stencil PDF, got {other:?}"),
            }
        }
    }

    #[test]
    fn inspects_large_nested_page_tree_linearly_with_inherited_rotation_parity() {
        // Build a 1,200-page nested tree (24 branches x 50 pages) with inherited
        // integer and Real /Rotate entries to prove O(N) traversal and exact
        // rotation / popplerRotation parity on both full and selected reads.
        const BRANCHES: usize = 24;
        const PAGES_PER_BRANCH: usize = 50;
        const TOTAL_PAGES: usize = BRANCHES * PAGES_PER_BRANCH;

        let mut doc = Document::with_version("1.7");
        let root_id = doc.new_object_id();
        let mut root_kids = Vec::with_capacity(BRANCHES);
        let mut expected_rotations: Vec<(i64, i64)> = Vec::with_capacity(TOTAL_PAGES);

        for branch_index in 0..BRANCHES {
            let gp_id = doc.new_object_id();
            let mid_id = doc.new_object_id();
            let mut branch_kids = Vec::with_capacity(PAGES_PER_BRANCH);

            let (gp_rot, mid_rot, leaf_rot, expected_evb, expected_poppler) = match branch_index % 4
            {
                // Inherited int 90 overridden by leaf Real 0.0 -> EVB 0, Poppler 90
                0 => (
                    Some(Object::Integer(90)),
                    None,
                    Some(Object::Real(0.0)),
                    0_i64,
                    90_i64,
                ),
                // Inherited Real -90.0 below grandparent int 180 -> EVB 270, Poppler 180
                1 => (
                    Some(Object::Integer(180)),
                    Some(Object::Real(-90.0)),
                    None,
                    270_i64,
                    180_i64,
                ),
                // Inherited int 270 -> EVB 270, Poppler 270
                2 => (None, Some(Object::Integer(270)), None, 270_i64, 270_i64),
                // Direct leaf Real 90.0 -> EVB 90, Poppler 0
                _ => (None, None, Some(Object::Real(90.0)), 90_i64, 0_i64),
            };

            for _ in 0..PAGES_PER_BRANCH {
                let mut page = dictionary! {
                    "Type" => "Page",
                    "Parent" => mid_id,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
                };
                if let Some(rot) = &leaf_rot {
                    page.set("Rotate", rot.clone());
                }
                let page_id = doc.add_object(page);
                branch_kids.push(Object::Reference(page_id));
                expected_rotations.push((expected_evb, expected_poppler));
            }

            let mut mid = dictionary! {
                "Type" => "Pages",
                "Parent" => gp_id,
                "Kids" => branch_kids,
                "Count" => PAGES_PER_BRANCH as i64,
            };
            if let Some(rot) = mid_rot {
                mid.set("Rotate", rot);
            }
            doc.set_object(mid_id, mid);

            let mut gp = dictionary! {
                "Type" => "Pages",
                "Parent" => root_id,
                "Kids" => vec![Object::Reference(mid_id)],
                "Count" => PAGES_PER_BRANCH as i64,
            };
            if let Some(rot) = gp_rot {
                gp.set("Rotate", rot);
            }
            doc.set_object(gp_id, gp);
            root_kids.push(Object::Reference(gp_id));
        }

        doc.set_object(
            root_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => root_kids,
                "Count" => TOTAL_PAGES as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_id,
        });
        doc.trailer.set("Root", catalog_id);

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let started = std::time::Instant::now();
        let all_json: serde_json::Value =
            serde_json::from_slice(&inspect_scan_cleanup_pdf_bytes(&bytes, &[]).unwrap()).unwrap();
        let elapsed = started.elapsed();

        assert_eq!(all_json["pageCount"], TOTAL_PAGES);
        let inspected_pages = all_json["pages"].as_array().unwrap();
        assert_eq!(inspected_pages.len(), TOTAL_PAGES);
        for (index, page) in inspected_pages.iter().enumerate() {
            let (expected_evb, expected_poppler) = expected_rotations[index];
            assert_eq!(
                page["rotation"].as_i64(),
                Some(expected_evb),
                "EVB rotation mismatch on page {}",
                index + 1
            );
            assert_eq!(
                page["popplerRotation"].as_i64(),
                Some(expected_poppler),
                "Poppler rotation mismatch on page {}",
                index + 1
            );
        }

        // O(N^2) rescanning on 1,200 pages takes multiple seconds in debug mode;
        // linear ancestor forwarding finishes well within a second.
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "expected linear inspection on {TOTAL_PAGES}-page tree, took {elapsed:?}"
        );

        // Selected subset path uses page_id_with_ancestors and matches full traversal.
        let subset_numbers = [1_u32, 51, 101, 151, 600, 1200];
        let subset_json: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_bytes(&bytes, &subset_numbers).unwrap(),
        )
        .unwrap();
        let subset_pages = subset_json["pages"].as_array().unwrap();
        assert_eq!(subset_pages.len(), subset_numbers.len());
        for (idx, &page_num) in subset_numbers.iter().enumerate() {
            assert_eq!(subset_pages[idx], inspected_pages[(page_num - 1) as usize]);
        }
    }

    #[test]
    fn inventories_masked_layers_inside_forms_like_pdfimages() {
        let (mut document, page_id) = create_test_document();
        let mask_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2000,
                "Height" => 1000,
                "ImageMask" => true,
            },
            Vec::new(),
        ));
        let foreground_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 100,
                "Height" => 50,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Mask" => mask_id,
            },
            Vec::new(),
        ));
        let background_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 500,
                "Height" => 250,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            Vec::new(),
        ));
        let form_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
                "Matrix" => vec![2.into(), 0.into(), 0.into(), 2.into(), 0.into(), 0.into()],
                "Resources" => dictionary! {"XObject" => dictionary! {"Fg" => foreground_id}},
            },
            b"/Fg Do".to_vec(),
        ));
        let content_id = document.add_object(Stream::new(
            Dictionary::new(),
            b"q 200 0 0 100 0 0 cm /Bg Do Q q 100 0 0 50 0 0 cm /Layer Do /Layer Do Q".to_vec(),
        ));
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set(
            "Resources",
            dictionary! {"XObject" => dictionary! {"Bg" => background_id, "Layer" => form_id}},
        );
        page.set("Contents", content_id);
        page.set("Annots", vec![]);

        let inventory = page_raster_inventory(&document, page_id, 1 << 20).unwrap();

        assert!(inventory.complete);
        assert!(!page_has_annotations(&document, page_id).unwrap());
        let summary = |u: &RasterUse| {
            (
                u.kind,
                u.width_px,
                u.height_px,
                u.bits_per_component,
                u.object_number,
                u.actual_object_number,
                u.image_ordinal,
                u.x_ppi,
                u.y_ppi,
            )
        };
        assert_eq!(
            inventory.uses.iter().map(summary).collect::<Vec<_>>(),
            vec![
                (
                    "image",
                    500,
                    250,
                    8,
                    background_id.0,
                    background_id.0,
                    0,
                    180,
                    180
                ),
                (
                    "image",
                    100,
                    50,
                    8,
                    foreground_id.0,
                    foreground_id.0,
                    1,
                    36,
                    36
                ),
                (
                    "mask",
                    2000,
                    1000,
                    1,
                    foreground_id.0,
                    mask_id.0,
                    2,
                    720,
                    720
                ),
                (
                    "image",
                    100,
                    50,
                    8,
                    foreground_id.0,
                    foreground_id.0,
                    3,
                    36,
                    36
                ),
                (
                    "mask",
                    2000,
                    1000,
                    1,
                    foreground_id.0,
                    mask_id.0,
                    4,
                    720,
                    720
                ),
            ],
        );
    }

    #[test]
    fn inventories_indirect_form_matrix_identically_to_direct_matrix() {
        let build_nested = |indirect_outer_matrix: bool, bad_matrix: bool| {
            let (mut document, page_id) = create_test_document();
            let image_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 200,
                    "Height" => 400,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                Vec::new(),
            ));
            let inner_scale_y = document.add_object(Object::Real(2.0 / 3.0));
            let inner_matrix: Object = if indirect_outer_matrix {
                vec![
                    2.into(),
                    0.into(),
                    0.into(),
                    inner_scale_y.into(),
                    0.into(),
                    0.into(),
                ]
                .into()
            } else {
                vec![
                    2.into(),
                    0.into(),
                    0.into(),
                    Object::Real(2.0 / 3.0),
                    0.into(),
                    0.into(),
                ]
                .into()
            };
            let inner_form_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 25.into(), 100.into()],
                    "Matrix" => inner_matrix,
                    "Resources" => dictionary! {"XObject" => dictionary! {"Im0" => image_id}},
                },
                b"q 25 0 0 100 0 0 cm /Im0 Do Q".to_vec(),
            ));
            let outer_matrix: Object = if bad_matrix {
                document
                    .add_object(vec![2.into(), 0.into(), 0.into()])
                    .into()
            } else if indirect_outer_matrix {
                let scale_x = document.add_object(Object::Integer(2));
                let scale_y = document.add_object(Object::Integer(3));
                document
                    .add_object(vec![
                        scale_x.into(),
                        0.into(),
                        0.into(),
                        scale_y.into(),
                        0.into(),
                        0.into(),
                    ])
                    .into()
            } else {
                vec![2.into(), 0.into(), 0.into(), 3.into(), 0.into(), 0.into()].into()
            };
            let outer_form_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 50.into(), 67.into()],
                    "Matrix" => outer_matrix,
                    "Resources" => dictionary! {"XObject" => dictionary! {"Fx0" => inner_form_id}},
                },
                b"/Fx0 Do".to_vec(),
            ));
            let content_id =
                document.add_object(Stream::new(Dictionary::new(), b"/Fx0 Do".to_vec()));
            let page = document.get_dictionary_mut(page_id).unwrap();
            page.set("MediaBox", vec![0.into(), 0.into(), 100.into(), 200.into()]);
            page.set(
                "Resources",
                dictionary! {"XObject" => dictionary! {"Fx0" => outer_form_id}},
            );
            page.set("Contents", content_id);
            (document, page_id, image_id)
        };

        let (direct_doc, direct_page, direct_img) = build_nested(false, false);
        let (indirect_doc, indirect_page, indirect_img) = build_nested(true, false);
        let (bad_doc, bad_page, _) = build_nested(false, true);

        let direct = page_raster_inventory(&direct_doc, direct_page, 1 << 20).unwrap();
        let indirect = page_raster_inventory(&indirect_doc, indirect_page, 1 << 20).unwrap();
        let bad = page_raster_inventory(&bad_doc, bad_page, 1 << 20).unwrap();

        assert!(direct.complete);
        assert!(indirect.complete);
        let summary = |u: &RasterUse| {
            (
                u.kind,
                u.width_px,
                u.height_px,
                u.bits_per_component,
                u.object_number,
                u.x_ppi,
                u.y_ppi,
            )
        };
        assert_eq!(
            direct.uses.iter().map(summary).collect::<Vec<_>>(),
            vec![("image", 200, 400, 8, direct_img.0, 144, 144)]
        );
        assert_eq!(
            indirect.uses.iter().map(summary).collect::<Vec<_>>(),
            vec![("image", 200, 400, 8, indirect_img.0, 144, 144)]
        );
        assert!(!bad.complete);
        assert!(bad.uses.is_empty());

        // Equivalent indirect /Matrix on an annotation appearance matches direct placement.
        let build_annot = |indirect: bool| {
            let (mut document, page_id) = create_test_document();
            let image_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 200,
                    "Height" => 400,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                Vec::new(),
            ));
            let inner_form_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 25.into(), 100.into()],
                    "Matrix" => vec![2.into(), 0.into(), 0.into(), Object::Real(2.0 / 3.0), 0.into(), 0.into()],
                    "Resources" => dictionary! {"XObject" => dictionary! {"Im0" => image_id}},
                },
                b"q 25 0 0 100 0 0 cm /Im0 Do Q".to_vec(),
            ));
            let matrix_obj: Object = if indirect {
                document
                    .add_object(vec![
                        2.into(),
                        0.into(),
                        0.into(),
                        3.into(),
                        0.into(),
                        0.into(),
                    ])
                    .into()
            } else {
                vec![2.into(), 0.into(), 0.into(), 3.into(), 0.into(), 0.into()].into()
            };
            let appearance_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 50.into(), 67.into()],
                    "Matrix" => matrix_obj,
                    "Resources" => dictionary! {"XObject" => dictionary! {"Fx0" => inner_form_id}},
                },
                b"/Fx0 Do".to_vec(),
            ));
            let annot_id = document.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Stamp",
                "Rect" => vec![0.into(), 0.into(), 50.into(), 100.into()],
                "AP" => dictionary! {"N" => appearance_id},
            });
            let content_id = document.add_object(Stream::new(Dictionary::new(), Vec::new()));
            let page = document.get_dictionary_mut(page_id).unwrap();
            page.set("Contents", content_id);
            page.set("Annots", vec![annot_id.into()]);
            (document, page_id)
        };
        let (annot_direct_doc, annot_direct_page) = build_annot(false);
        let (annot_indirect_doc, annot_indirect_page) = build_annot(true);
        let annot_direct =
            page_raster_inventory(&annot_direct_doc, annot_direct_page, 1 << 20).unwrap();
        let annot_indirect =
            page_raster_inventory(&annot_indirect_doc, annot_indirect_page, 1 << 20).unwrap();
        assert!(annot_direct.complete && annot_indirect.complete);
        assert_eq!(annot_direct.uses.len(), 1);
        assert_eq!(annot_direct.uses[0].x_ppi, 288);
        assert_eq!(annot_direct.uses[0].y_ppi, 289);
        assert_eq!(annot_indirect.uses[0].x_ppi, 288);
        assert_eq!(annot_indirect.uses[0].y_ppi, 289);
    }

    #[test]
    fn inventories_what_pdfimages_lists_beyond_page_content() {
        let (mut document, page_id) = create_test_document();
        let image = |document: &mut Document, extra: Dictionary| {
            let mut dictionary = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 10,
                "Height" => 10,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            };
            for (key, value) in extra {
                dictionary.set(key, value);
            }
            document.add_object(Stream::new(dictionary, Vec::new()))
        };
        // Indirect facts: a one-bit image whose size and depth are references.
        let width_id = document.add_object(10);
        let bits_id = document.add_object(1);
        let indirect = image(
            &mut document,
            dictionary! {"Width" => width_id, "BitsPerComponent" => bits_id},
        );
        // An explicit mask overridden by a soft mask is not painted.
        let hard_mask = image(&mut document, dictionary! {"ImageMask" => true});
        let soft_mask = image(&mut document, Dictionary::new());
        let masked = image(
            &mut document,
            dictionary! {"Mask" => hard_mask, "SMask" => soft_mask},
        );
        // An image in a layer the default configuration turns off.
        let layer = document.add_object(dictionary! {"Type" => "OCG", "Name" => "Hidden"});
        let hidden = image(&mut document, Dictionary::new());
        document.objects.insert(
            document
                .trailer
                .get(b"Root")
                .unwrap()
                .as_reference()
                .unwrap(),
            Object::Dictionary({
                let mut catalog = document.catalog().unwrap().clone();
                catalog.set(
                    "OCProperties",
                    dictionary! {
                        "OCGs" => vec![layer.into()],
                        "D" => dictionary! {"OFF" => vec![layer.into()]},
                    },
                );
                catalog
            }),
        );
        // A stamp's appearance painting an image at 36 points per 10 pixels.
        let stamp_image = image(&mut document, Dictionary::new());
        let appearance = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
                "Resources" => dictionary! {"XObject" => dictionary! {"S" => stamp_image}},
            },
            b"/S Do".to_vec(),
        ));
        let content_id = document.add_object(Stream::new(
            Dictionary::new(),
            [
                b"q 7.2 0 0 7.2 0 0 cm /I Do Q".as_slice(),
                b"q 288 0 0 288 0 0 cm /M Do Q",
                b"/OC /L BDC q 72 0 0 72 0 0 cm /H Do BI /W 5 /H 5 /BPC 1 /CS /G ID \x00\x00\x00\x00\x00 EI Q EMC",
                b"q 1440 0 0 1440 0 0 cm BI /W 2 /H 2 /BPC 8 /CS /DeviceGray ID \x00\x00\x00\x00 EI Q",
            ]
            .join(&b' '),
        ));
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set(
            "Resources",
            dictionary! {
                "XObject" => dictionary! {"I" => indirect, "M" => masked, "H" => hidden},
                "Properties" => dictionary! {"L" => layer},
            },
        );
        page.set("Contents", content_id);
        page.set(
            "Annots",
            vec![dictionary! {
                "Subtype" => "Stamp",
                "Rect" => vec![0.into(), 0.into(), 36.into(), 36.into()],
                "AP" => dictionary! {"N" => appearance},
            }
            .into()],
        );

        let inventory = page_raster_inventory(&document, page_id, 1 << 20).unwrap();

        assert!(inventory.complete);
        let summary = |u: &RasterUse| {
            (
                u.kind,
                u.width_px,
                u.height_px,
                u.bits_per_component,
                u.object_number,
                u.x_ppi,
                u.y_ppi,
            )
        };
        assert_eq!(
            inventory.uses.iter().map(summary).collect::<Vec<_>>(),
            vec![
                ("image", 10, 10, 1, indirect.0, 100, 100),
                // 10 pixels over 288 points is 2.5, printed as 2.
                ("image", 10, 10, 8, masked.0, 2, 2),
                ("smask", 10, 10, 8, masked.0, 2, 2),
                // 2 pixels over 1,440 points prints below one, parsed as zero.
                ("image", 2, 2, 8, 0, 0, 0),
                ("image", 10, 10, 8, stamp_image.0, 20, 20),
            ],
        );
    }

    #[test]
    fn lists_inline_images_lopdf_cannot_decode_and_off_appearances() {
        let (mut document, page_id) = create_test_document();
        let image = |document: &mut Document, width: i64| {
            document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => width,
                    "Height" => 10,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                Vec::new(),
            ))
        };
        let form = |document: &mut Document, image_id: ObjectId| {
            document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
                    "Resources" => dictionary! {"XObject" => dictionary! {"S" => image_id}},
                },
                b"/S Do".to_vec(),
            ))
        };
        let on_image = image(&mut document, 20);
        let off_image = image(&mut document, 30);
        let on = form(&mut document, on_image);
        let off = form(&mut document, off_image);
        // An abbreviated colour space and a filter: lopdf skips this image.
        let content_id = document.add_object(Stream::new(
            Dictionary::new(),
            b"q 72 0 0 72 0 0 cm BI /W 3 /H 4 /BPC 8 /CS /G /F /DCT ID \xff\xd8\xff\xd9 EI Q"
                .to_vec(),
        ));
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set("Contents", content_id);
        page.set(
            "Annots",
            vec![dictionary! {
                "Subtype" => "Widget",
                "Rect" => vec![0.into(), 0.into(), 72.into(), 72.into()],
                "AP" => dictionary! {"N" => dictionary! {"On" => on, "Off" => off}},
            }
            .into()],
        );

        let inventory = page_raster_inventory(&document, page_id, 1 << 20).unwrap();

        assert!(inventory.complete);
        let summary = |u: &RasterUse| {
            (
                u.kind,
                u.width_px,
                u.height_px,
                u.bits_per_component,
                u.object_number,
                u.x_ppi,
                u.y_ppi,
            )
        };
        assert_eq!(
            inventory.uses.iter().map(summary).collect::<Vec<_>>(),
            vec![
                ("image", 3, 4, 8, 0, 3, 4),
                // Without /AS the Off appearance is the one shown.
                ("image", 30, 10, 8, off_image.0, 30, 10),
            ],
        );
    }

    #[test]
    fn marks_inline_images_and_form_cycles_as_unmeasured() {
        let (mut document, page_id) = create_test_document();
        let form_id = document.new_object_id();
        document.objects.insert(
            form_id,
            Object::Stream(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
                    "Resources" => dictionary! {"XObject" => dictionary! {"Self" => form_id}},
                },
                b"/Self Do".to_vec(),
            )),
        );
        let content_id = document.add_object(Stream::new(Dictionary::new(), b"/Loop Do".to_vec()));
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set(
            "Resources",
            dictionary! {"XObject" => dictionary! {"Loop" => form_id}},
        );
        page.set("Contents", content_id);
        page.set("Annots", vec![dictionary! {"Subtype" => "Link"}.into()]);

        let inventory = page_raster_inventory(&document, page_id, 1 << 20).unwrap();

        assert!(!inventory.complete);
        assert!(inventory.uses.is_empty());
        assert!(page_has_annotations(&document, page_id).unwrap());
    }

    /// Every measured pdftoppm vector, from its PDF through the page's paint
    /// program, decoding and the scan kernel: exact pixels for every filter
    /// except JPEG, which is reported as near.
    #[test]
    fn leaves_an_image_under_optional_content_to_the_general_renderer() {
        let input = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scan-cleanup/tests/fixtures/source-raster/gray8-false/input.pdf"
        );
        let mut document = Document::load_mem(&std::fs::read(input).unwrap()).unwrap();
        let request = || ScanRasterRequest {
            page_number: 1,
            dpi: 72.0,
            scale_to: None,
            render_box: ScanRasterBox::CropBox,
            include_annotations: false,
            native_samples_only: false,
            prefer_native_samples: false,
            slice: None,
            max_pixels: 1 << 20,
            max_source_image_pixels: None,
        };
        assert!(matches!(
            render_scan_cleanup_raster(&document, request()),
            Ok(ScanRaster::Raster { .. })
        ));
        // Poppler hides the image when its group is off; only a general
        // renderer evaluates the group.
        let group = document
            .add_object(dictionary! {"Type" => "OCG", "Name" => Object::string_literal("Scan")});
        for object in document.objects.values_mut() {
            if let Ok(stream) = object.as_stream_mut() {
                if stream.dict.get(b"Subtype").and_then(Object::as_name).ok()
                    == Some(b"Image".as_slice())
                {
                    stream.dict.set("OC", group);
                }
            }
        }
        assert!(matches!(
            render_scan_cleanup_raster(&document, request()),
            Ok(ScanRaster::Unsupported("page uses optional content"))
        ));
    }

    #[test]
    fn lossless_scan_keeps_the_original_view_unless_the_crop_changed() {
        use crate::pdf_source::SourcePdfPageOpsExt as _;

        let input = include_bytes!("../tests/fixtures/scan-raster-written-real/input.pdf");
        let scan = ScanSource::open(input).unwrap();
        let outline = scan.outline().unwrap();
        let height = outline[0]["heightPoints"].as_f64().unwrap();
        let plan = serde_json::json!({"pages": [{
            "sourcePageIndex": 0, "rotationQuarterTurns": 0, "wholePage": true,
            "outputs": [{"cropRect": {"x": 0, "y": 0, "width": 576, "height": height}}],
        }]});
        let saved_view = |bytes: &[u8]| {
            let pdf = crate::SourcePdf::open_plaintext(bytes, bytes.len() as u64).unwrap();
            let page = pdf.document.get_pages()[&1];
            let view = resolve_page_view(&pdf, page).unwrap();
            (
                [view.x1, view.y1, view.x2, view.y2],
                crate::resolve_page_rotation(&pdf, page).unwrap(),
            )
        };
        let split = |request: &serde_json::Value| {
            let (saved, _) = scan.split(&serde_json::to_vec(request).unwrap()).unwrap();
            saved_view(&saved)
        };

        // The inspection stores f32 boxes. At 150 dpi, rounding this page's
        // height to that value moves five rows of pixels in Poppler.
        let exact = [0., 0., 576., 418.08];
        let inspected = [0., 0., 576., height];
        assert_ne!(exact, inspected);
        assert_eq!(split(&plan), (exact, 0));
        let mut rotated = plan.clone();
        rotated["pages"][0]["rotationQuarterTurns"] = 1.into();
        assert_eq!(split(&rotated), (exact, 90));
        let mut cropped = plan.clone();
        cropped["pages"][0]["outputs"][0]["cropRect"]["height"] = 418.into();
        assert_eq!(split(&cropped), ([0., 0., 576., 418.], 0));
        let mut shifted = plan.clone();
        shifted["pages"][0]["outputs"][0]["cropRect"]["x"] = 1.into();
        assert_eq!(split(&shifted), ([1., 0., 577., height], 0));

        // A single automatic offcut can lack a deliberate kept region.
        let mut offcut = plan.clone();
        offcut["pages"][0]["wholePage"] = false.into();
        assert_eq!(split(&offcut), (inspected, 0));
        let mut clipped = plan.clone();
        clipped["pages"][0]["outputs"][0]["sourceClipRect"] =
            serde_json::json!({"x":0,"y":0,"width":500,"height":400});
        assert_eq!(split(&clipped), (inspected, 0));
        let mut moved = plan.clone();
        moved["pages"][0]["outputs"][0]["contentTransform"] =
            serde_json::json!({"scale":1,"translateX":1,"translateY":0});
        assert_eq!(split(&moved), (inspected, 0));

        // Direct split always treats the stated coordinates as explicit.
        let bytes = serde_json::to_vec(&plan).unwrap();
        let direct = crate::split_pages::split_pages_bytes(input, &bytes).unwrap();
        assert_eq!(saved_view(&direct.data), (inspected, 0));

        // Exercise the large-file writer with a small append base.
        let mut source =
            crate::SourcePdf::open_append_base(input.as_slice(), input.len() as u64).unwrap();
        let mut append = source.take_append_base().unwrap();
        let mut request = crate::split_pages::parse_split_pages(&bytes).unwrap();
        request.from_scan_inspection = true;
        crate::split_pages::split_pages_incremental(&mut append, Some(&source), &request).unwrap();
        let mut revised = input.to_vec();
        revised.extend(crate::build_incremental_revision(&mut append).unwrap());
        assert_eq!(saved_view(&revised), (exact, 0));
    }

    #[test]
    fn scan_restores_all_four_inherited_fractional_edges() {
        let (mut doc, page) = create_test_document();
        let parent = doc
            .get_dictionary(page)
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap();
        let edges = [12.34, 23.45, 588.34, 441.53];
        doc.get_dictionary_mut(parent).unwrap().set(
            "MediaBox",
            Object::Array(edges.map(|x| Object::Real(x as f32)).to_vec()),
        );
        let mut input = Vec::new();
        doc.save_to(&mut input).unwrap();
        let scan = ScanSource::open(&input).unwrap();
        let [x, y, right, top] = edges.map(|x| f64::from(x as f32));
        let plan = serde_json::json!({"pages":[{
            "sourcePageIndex":0, "rotationQuarterTurns":0, "wholePage":true,
            "outputs":[{"cropRect":{"x":x,"y":y,"width":right-x,"height":top-y}}]
        }]});
        let (saved, _) = scan.split(&serde_json::to_vec(&plan).unwrap()).unwrap();
        let pdf = crate::SourcePdf::open_plaintext(saved.as_slice(), saved.len() as u64).unwrap();
        let page = pdf.document.get_pages()[&1];
        let view = resolve_page_view(&pdf, page).unwrap();
        assert_eq!([view.x1, view.y1, view.x2, view.y2], edges);
    }

    #[test]
    fn places_an_image_by_the_reals_its_producer_wrote() {
        // A 576 x 418.08 pt page scales its 8 x 6 image to 1201 x 872 at
        // 150 DPI only when 418.08 is read as the double Poppler parses; its
        // f32 neighbour gives 871 rows and moves the row boundary at 436.
        // `expected.ppm` is bundled Poppler 26.02.0 `pdftoppm -cropbox
        // -hide-annotations -r 150 -x 0 -y 433 -W 2 -H 6`.
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/scan-raster-written-real"
        );
        let document =
            Document::load_mem(&std::fs::read(format!("{fixture}/input.pdf")).unwrap()).unwrap();
        let expected = std::fs::read(format!("{fixture}/expected.ppm")).unwrap();
        let request = ScanRasterRequest {
            page_number: 1,
            dpi: 150.0,
            scale_to: None,
            render_box: ScanRasterBox::CropBox,
            include_annotations: false,
            native_samples_only: false,
            prefer_native_samples: false,
            slice: Some(ScanRasterSlice {
                x: 0,
                y: 433,
                width: 2,
                height: 6,
            }),
            max_pixels: 1 << 20,
            max_source_image_pixels: None,
        };
        let ScanRaster::Raster { rgb, .. } =
            render_scan_cleanup_raster(&document, request).unwrap()
        else {
            panic!("the page is a scan the kernel paints");
        };
        assert_eq!(rgb, expected[expected.len() - 2 * 6 * 3..]);
    }

    #[test]
    fn renders_every_measured_vector_pdf_as_pdftoppm_does() {
        let fixtures = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scan-cleanup/tests/fixtures/source-raster"
        );
        let mut directories: Vec<_> = std::fs::read_dir(fixtures)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        directories.sort();
        assert_eq!(directories.len(), 64);
        let mut failures = Vec::new();
        for directory in &directories {
            let name = directory
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let vector: serde_json::Value =
                serde_json::from_slice(&std::fs::read(directory.join("vector.json")).unwrap())
                    .unwrap();
            let flags: Vec<&str> = vector["command_flags"]
                .as_array()
                .unwrap()
                .iter()
                .map(|flag| flag.as_str().unwrap())
                .collect();
            let region = vector["requested_region"].as_array().map(|region| {
                let value = |index: usize| region[index].as_u64().unwrap() as u32;
                ScanRasterSlice {
                    x: value(0),
                    y: value(1),
                    width: value(2),
                    height: value(3),
                }
            });
            let request = ScanRasterRequest {
                page_number: 1,
                dpi: vector["requested_dpi"].as_f64().unwrap(),
                scale_to: vector["scale_to"].as_u64().map(|pixels| pixels as u32),
                render_box: if flags.contains(&"-cropbox") {
                    ScanRasterBox::CropBox
                } else {
                    ScanRasterBox::MediaBox
                },
                include_annotations: false,
                native_samples_only: false,
                prefer_native_samples: false,
                slice: region,
                max_pixels: 1 << 20,
                max_source_image_pixels: None,
            };
            let document =
                Document::load_mem(&std::fs::read(directory.join("input.pdf")).unwrap()).unwrap();
            let expected = std::fs::read(directory.join("expected.ppm")).unwrap();
            let header_end = expected
                .iter()
                .enumerate()
                .filter(|(_, byte)| byte.is_ascii_whitespace())
                .nth(3)
                .unwrap()
                .0
                + 1;
            let filters = |filter: &str| {
                vector["layers"].as_array().unwrap().iter().any(|layer| {
                    layer["filter"] == filter || layer["soft_mask"]["filter"] == filter
                })
            };
            let near = filters("DCTDecode");
            match render_scan_cleanup_raster(&document, request).unwrap() {
                ScanRaster::Raster {
                    rgb, compatibility, ..
                } => {
                    let expected_compatibility = if near {
                        SampleCompatibility::Near
                    } else {
                        SampleCompatibility::Exact
                    };
                    if compatibility != expected_compatibility {
                        failures.push(format!("{name}: compatibility {compatibility:?}"));
                    } else if !near && rgb != expected[header_end..] {
                        failures.push(format!("{name}: pixels differ"));
                    }
                }
                ScanRaster::Unsupported(reason) => {
                    failures.push(format!("{name}: unsupported ({reason})"))
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} vectors failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    fn scan_request_72() -> ScanRasterRequest {
        ScanRasterRequest {
            page_number: 1,
            dpi: 72.0,
            scale_to: None,
            render_box: ScanRasterBox::CropBox,
            include_annotations: false,
            native_samples_only: false,
            prefer_native_samples: false,
            slice: None,
            max_pixels: 1 << 20,
            max_source_image_pixels: None,
        }
    }

    fn single_image_document(
        image_dict: Dictionary,
        image_bytes: Vec<u8>,
        content: &[u8],
        extra_resources: Dictionary,
    ) -> (Document, ObjectId) {
        let (mut document, page_id) = create_test_document();
        let image_id = document.add_object(Stream::new(image_dict, image_bytes));
        let content_id = document.add_object(Stream::new(Dictionary::new(), content.to_vec()));
        let mut resources = extra_resources;
        resources.set("XObject", dictionary! { "Scan" => image_id });
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set("MediaBox", vec![0.into(), 0.into(), 200.into(), 200.into()]);
        page.set("Resources", resources);
        page.set("Contents", content_id);
        (document, page_id)
    }

    fn encode_solid_red_jpeg_16x16() -> Vec<u8> {
        let mut encoded = Vec::new();
        let encoder = jpeg_encoder::Encoder::new(&mut encoded, 95);
        let pixels = [255u8, 0, 0].repeat(16 * 16);
        encoder
            .encode(&pixels, 16, 16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        encoded
    }

    fn with_adobe_app14_marker(jpeg: &[u8], transform: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(jpeg.len() + 16);
        out.extend_from_slice(&jpeg[..2]);
        out.extend_from_slice(&[
            0xFF, 0xEE, 0x00, 0x0E, b'A', b'd', b'o', b'b', b'e', 0x00, 0x64, 0x00, 0x00, 0x00,
            0x00, transform,
        ]);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    fn ascii85_encode(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in data.chunks(4) {
            if chunk.len() == 4 && chunk == [0, 0, 0, 0] {
                out.push(b'z');
                continue;
            }
            let mut padded = [0u8; 4];
            padded[..chunk.len()].copy_from_slice(chunk);
            let mut value = u32::from_be_bytes(padded);
            let mut digits = [0u8; 5];
            for digit in digits.iter_mut().rev() {
                *digit = (value % 85) as u8 + b'!';
                value /= 85;
            }
            out.extend_from_slice(&digits[..chunk.len() + 1]);
        }
        out.extend_from_slice(b"~>");
        out
    }

    fn ascii_hex_encode(data: &[u8]) -> Vec<u8> {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut out = Vec::with_capacity(data.len() * 2 + 1);
        for &byte in data {
            out.push(HEX[(byte >> 4) as usize]);
            out.push(HEX[(byte & 0x0F) as usize]);
        }
        out.push(b'>');
        out
    }

    #[test]
    fn cleanup_keeps_source_samples_in_an_aligned_scan_and_its_detail_slice() {
        let samples = [0, 255, 32, 228, 255, 0, 128, 64];
        let (mut doc, page_id) = single_image_document(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 4,
                "Height" => 2, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            },
            samples.to_vec(),
            b"q 4 0 0 2 0 0 cm /Scan Do Q BT 3 Tr (OCR) Tj ET",
            Dictionary::new(),
        );
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("MediaBox", vec![0.into(), 0.into(), 4.into(), 2.into()]);
        let render = |doc: &Document, prefer_native_samples, slice| {
            let request = ScanRasterRequest {
                prefer_native_samples,
                slice,
                ..scan_request_72()
            };
            let ScanRaster::Raster { rgb, .. } = render_scan_cleanup_raster(doc, request).unwrap()
            else {
                panic!(
                    "expected a raster with prefer_native_samples={}",
                    request.prefer_native_samples
                );
            };
            rgb
        };
        let rgb = |pixels: &[u8]| pixels.iter().flat_map(|&v| [v; 3]).collect::<Vec<_>>();
        // Ordinary Poppler sampling draws this 4x2 scan into 5x3 pixels and
        // clips the last row/column. The saved grid still *reports* 4x2.
        assert_ne!(render(&doc, false, None), rgb(&samples));
        assert_eq!(render(&doc, true, None), rgb(&samples));
        let detail = ScanRasterSlice {
            x: 1,
            y: 1,
            width: 2,
            height: 1,
        };
        assert_eq!(render(&doc, true, Some(detail)), rgb(&samples[5..7]));
        let edge = ScanRasterSlice { x: 3, ..detail };
        assert_eq!(render(&doc, true, Some(edge)), rgb(&samples[7..]));
        let outside = ScanRasterRequest {
            prefer_native_samples: true,
            slice: Some(ScanRasterSlice { x: 4, ..detail }),
            ..scan_request_72()
        };
        assert!(render_scan_cleanup_raster(&doc, outside).is_err());

        // On a wider page this same detail lies inside a partial image. The
        // preview must use the same filtering as the full page.
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("MediaBox", vec![0.into(), 0.into(), 5.into(), 2.into()]);
        let full = render(&doc, true, None);
        assert_eq!(full, render(&doc, false, None));
        assert_eq!(render(&doc, true, Some(detail)), full[6 * 3..8 * 3]);
    }

    #[test]
    fn cleanup_never_copies_an_image_under_a_visible_overlay() {
        let (doc, _) = single_image_document(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 200,
                "Height" => 200, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            },
            vec![255; 200 * 200],
            b"q 200 0 0 200 0 0 cm /Scan Do Q BT 0 Tr (visible) Tj ET",
            Dictionary::new(),
        );
        let request = ScanRasterRequest {
            prefer_native_samples: true,
            ..scan_request_72()
        };
        assert!(matches!(
            render_scan_cleanup_raster(&doc, request).unwrap(),
            ScanRaster::Unsupported("page paints vectors or visible text over its images")
        ));
    }

    #[test]
    fn declines_truncated_scan_programs_before_copying_native_pixels() {
        let (doc, _) = single_image_document(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 200,
                "Height" => 200, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            },
            vec![0; 200 * 200],
            // The permissive parser stops at @. PDF.js recovers and paints the red overlay.
            b"q 200 0 0 200 0 0 cm /Scan Do Q @ 1 0 0 rg 0 0 200 200 re f",
            Dictionary::new(),
        );
        for native_samples_only in [false, true] {
            let request = ScanRasterRequest {
                native_samples_only,
                ..scan_request_72()
            };
            assert!(matches!(
                render_scan_cleanup_raster(&doc, request).unwrap(),
                ScanRaster::Unsupported("unparseable page content stream")
            ));
        }
    }

    #[test]
    fn only_a_single_rectangular_clip_covering_the_selected_page_is_redundant() {
        let paint = |path: &str| {
            let (mut doc, page_id) = single_image_document(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image", "Width" => 1,
                    "Height" => 1, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
                },
                vec![0x20],
                format!("q 2 0 0 2 0 0 cm {path} 100 0 0 100 0 0 cm /Scan Do Q").as_bytes(),
                Dictionary::new(),
            );
            let page = doc.get_dictionary_mut(page_id).unwrap();
            page.set(
                "CropBox",
                vec![10.into(), 20.into(), 190.into(), 180.into()],
            );
            page.set("UserUnit", 2);
            let mut request = scan_request_72();
            request.render_box = ScanRasterBox::Viewport;
            request.include_annotations = true;
            render_scan_cleanup_raster(&doc, request).unwrap()
        };
        let control = paint("");
        assert!(matches!(
            control,
            ScanRaster::Raster {
                width: 360,
                height: 320,
                ..
            }
        ));
        assert_eq!(paint("5 10 90 80 re W n"), control);
        assert_eq!(paint("100 100 -100 -100 re W* n"), control);
        for clip in [
            "5 10 89.99 80 re W n",
            "10 10 5 5 re 0 0 100 100 re W* n",
            "0 0 100 100 re 10 10 5 5 re W* n",
            "0 0 m 100 0 l 100 100 l h W n",
            "0 0 100 100 re W n 0 0 5 5 re W n",
            "1 0.1 0 1 0 0 cm 0 0 100 100 re W n",
        ] {
            assert_eq!(paint(clip), ScanRaster::Unsupported("page clips"), "{clip}");
        }
    }

    #[test]
    fn rejects_default_color_spaces_and_catalog_output_intents() {
        let rgb_dict = || {
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            }
        };
        let cal_rgb = Object::Array(vec![
            Object::Name(b"CalRGB".to_vec()),
            dictionary! {
                "WhitePoint" => vec![0.9505.into(), 1.into(), 1.089.into()],
                "Gamma" => vec![4.into(), 4.into(), 4.into()],
            }
            .into(),
        ]);
        let cal_gray = Object::Array(vec![
            Object::Name(b"CalGray".to_vec()),
            dictionary! {
                "WhitePoint" => vec![0.9505.into(), 1.into(), 1.089.into()],
                "Gamma" => 2.2,
            }
            .into(),
        ]);
        let paint_full = b"q 200 0 0 200 0 0 cm /Scan Do Q";

        // Control without /DefaultRGB renders exact.
        let (control, _) = single_image_document(
            rgb_dict(),
            vec![0x88, 0xA0, 0xFF],
            paint_full,
            Dictionary::new(),
        );
        match render_scan_cleanup_raster(&control, scan_request_72()).unwrap() {
            ScanRaster::Raster {
                rgb,
                compatibility: SampleCompatibility::Exact,
                ..
            } => assert_eq!(&rgb[..3], &[0x88, 0xA0, 0xFF]),
            other => panic!("expected exact control raster, got {other:?}"),
        }

        // /DefaultRGB on page /Resources /ColorSpace refuses DeviceRGB image.
        let (default_rgb, _) = single_image_document(
            rgb_dict(),
            vec![0x88, 0xA0, 0xFF],
            paint_full,
            dictionary! { "ColorSpace" => dictionary! { "DefaultRGB" => cal_rgb.clone() } },
        );
        assert!(matches!(
            render_scan_cleanup_raster(&default_rgb, scan_request_72()),
            Ok(ScanRaster::Unsupported(
                "page remaps DeviceRGB with DefaultRGB"
            ))
        ));

        // /DefaultGray does NOT affect a DeviceRGB image, but DOES affect a DeviceGray image.
        let (default_gray_on_rgb, _) = single_image_document(
            rgb_dict(),
            vec![0x88, 0xA0, 0xFF],
            paint_full,
            dictionary! { "ColorSpace" => dictionary! { "DefaultGray" => cal_gray.clone() } },
        );
        assert!(matches!(
            render_scan_cleanup_raster(&default_gray_on_rgb, scan_request_72()),
            Ok(ScanRaster::Raster {
                compatibility: SampleCompatibility::Exact,
                ..
            })
        ));
        let (default_gray_on_gray, _) = single_image_document(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0x80],
            paint_full,
            dictionary! { "ColorSpace" => dictionary! { "DefaultGray" => cal_gray.clone() } },
        );
        assert!(matches!(
            render_scan_cleanup_raster(&default_gray_on_gray, scan_request_72()),
            Ok(ScanRaster::Unsupported(
                "page remaps DeviceGray with DefaultGray"
            ))
        ));

        // /DefaultRGB applies to an RGB-filled stencil (`rg`), and /DefaultGray to a gray-filled stencil (`g`).
        let stencil_dict = || {
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ImageMask" => true,
                "BitsPerComponent" => 1,
            }
        };
        let (rgb_stencil, _) = single_image_document(
            stencil_dict(),
            vec![0x00],
            b"q 0.5 0.2 0.8 rg 200 0 0 200 0 0 cm /Scan Do Q",
            dictionary! { "ColorSpace" => dictionary! { "DefaultRGB" => cal_rgb } },
        );
        assert!(matches!(
            render_scan_cleanup_raster(&rgb_stencil, scan_request_72()),
            Ok(ScanRaster::Unsupported(
                "page remaps DeviceRGB with DefaultRGB"
            ))
        ));
        let (gray_stencil, _) = single_image_document(
            stencil_dict(),
            vec![0x00],
            b"q 0.5 g 200 0 0 200 0 0 cm /Scan Do Q",
            dictionary! { "ColorSpace" => dictionary! { "DefaultGray" => cal_gray } },
        );
        assert!(matches!(
            render_scan_cleanup_raster(&gray_stencil, scan_request_72()),
            Ok(ScanRaster::Unsupported(
                "page remaps DeviceGray with DefaultGray"
            ))
        ));

        // Explicit /DefaultRGB null or identity /DeviceRGB stays exact.
        let (identity_default, _) = single_image_document(
            rgb_dict(),
            vec![0x88, 0xA0, 0xFF],
            paint_full,
            dictionary! { "ColorSpace" => dictionary! { "DefaultRGB" => "DeviceRGB", "DefaultGray" => Object::Null } },
        );
        assert!(matches!(
            render_scan_cleanup_raster(&identity_default, scan_request_72()),
            Ok(ScanRaster::Raster {
                compatibility: SampleCompatibility::Exact,
                ..
            })
        ));

        // Non-device catalog /OutputIntents refuses the page.
        let (mut with_intent, _) = single_image_document(
            rgb_dict(),
            vec![0x88, 0xA0, 0xFF],
            paint_full,
            Dictionary::new(),
        );
        let profile_id =
            with_intent.add_object(Stream::new(dictionary! { "N" => 3 }, vec![0u8; 16]));
        let catalog_id = with_intent
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        let mut catalog = with_intent.catalog().unwrap().clone();
        catalog.set(
            "OutputIntents",
            vec![dictionary! {
                "Type" => "OutputIntent",
                "S" => "GTS_PDFA1",
                "OutputConditionIdentifier" => Object::string_literal("sRGB"),
                "DestOutputProfile" => profile_id,
            }
            .into()],
        );
        with_intent
            .objects
            .insert(catalog_id, Object::Dictionary(catalog));
        assert!(matches!(
            render_scan_cleanup_raster(&with_intent, scan_request_72()),
            Ok(ScanRaster::Unsupported("document has output intents"))
        ));
        // A page cut out of the file has lost the intent, so the file answers.
        let allowed = |document: &Document| {
            let mut bytes = Vec::new();
            document.clone().save_to(&mut bytes).unwrap();
            ScanSource::open(&bytes).unwrap().allows_native_samples()
        };
        assert!(!allowed(&with_intent));

        // Empty /OutputIntents [] still renders exact.
        let mut empty_intent = with_intent;
        let mut catalog = empty_intent.catalog().unwrap().clone();
        catalog.set("OutputIntents", Vec::<Object>::new());
        empty_intent
            .objects
            .insert(catalog_id, Object::Dictionary(catalog));
        assert!(allowed(&empty_intent));
        assert!(matches!(
            render_scan_cleanup_raster(&empty_intent, scan_request_72()),
            Ok(ScanRaster::Raster {
                compatibility: SampleCompatibility::Exact,
                ..
            })
        ));
    }

    #[test]
    fn honors_dct_color_transform_and_app14_precedence_in_scan_raster() {
        let jfif_red = encode_solid_red_jpeg_16x16();
        let paint_full = b"q 200 0 0 200 0 0 cm /Scan Do Q";
        let jpeg_doc = |bytes: Vec<u8>, decode_parms: Option<Dictionary>| {
            let mut dict = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 16,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            };
            if let Some(parms) = decode_parms {
                dict.set("DecodeParms", parms);
            }
            single_image_document(dict, bytes, paint_full, Dictionary::new()).0
        };

        // ColorTransform 0 without APP14: raw YCbCr components (~76, 85, 255), near compatibility.
        let ct0_doc = jpeg_doc(
            jfif_red.clone(),
            Some(dictionary! { "ColorTransform" => 0 }),
        );
        match render_scan_cleanup_raster(&ct0_doc, scan_request_72()).unwrap() {
            ScanRaster::Raster {
                rgb,
                compatibility: SampleCompatibility::Near,
                ..
            } => {
                let px = &rgb[(100 * 200 + 100) * 3..(100 * 200 + 100) * 3 + 3];
                assert!(
                    (70..=82).contains(&px[0]) && (79..=91).contains(&px[1]) && px[2] > 245,
                    "expected raw YCbCr pixel, got {px:?}"
                );
            }
            other => panic!("expected near raster for ColorTransform 0, got {other:?}"),
        }

        // ColorTransform 1 without APP14: converted RGB red (~254, 0, 0), near compatibility.
        let ct1_doc = jpeg_doc(
            jfif_red.clone(),
            Some(dictionary! { "ColorTransform" => 1 }),
        );
        match render_scan_cleanup_raster(&ct1_doc, scan_request_72()).unwrap() {
            ScanRaster::Raster {
                rgb,
                compatibility: SampleCompatibility::Near,
                ..
            } => {
                let px = &rgb[(100 * 200 + 100) * 3..(100 * 200 + 100) * 3 + 3];
                assert!(px[0] > 240 && px[1] < 10 && px[2] < 10, "got {px:?}");
            }
            other => panic!("expected near raster for ColorTransform 1, got {other:?}"),
        }

        // Adobe APP14 transform=1 overrides PDF ColorTransform 0 -> red.
        let app14_doc = jpeg_doc(
            with_adobe_app14_marker(&jfif_red, 1),
            Some(dictionary! { "ColorTransform" => 0 }),
        );
        match render_scan_cleanup_raster(&app14_doc, scan_request_72()).unwrap() {
            ScanRaster::Raster { rgb, .. } => {
                let px = &rgb[(100 * 200 + 100) * 3..(100 * 200 + 100) * 3 + 3];
                assert!(
                    px[0] > 240 && px[1] < 10 && px[2] < 10,
                    "APP14=1 must override ColorTransform 0, got {px:?}"
                );
            }
            other => panic!("expected raster when APP14 overrides ColorTransform, got {other:?}"),
        }

        // Invalid ColorTransform without APP14 returns Unsupported.
        let bad_ct_doc = jpeg_doc(jfif_red, Some(dictionary! { "ColorTransform" => 2 }));
        assert!(matches!(
            render_scan_cleanup_raster(&bad_ct_doc, scan_request_72()),
            Ok(ScanRaster::Unsupported("image filter is not supported"))
        ));
    }

    #[test]
    fn decodes_ccitt_rows_zero_and_transport_filter_chains_and_refuses_jbig2_globals() {
        let paint_full = b"q 200 0 0 200 0 0 cm /Scan Do Q";

        // CCITT Group 4 with /Rows 0 (and omitted /Rows) matches /Rows 8 exactly.
        let g4_white = vec![0xFF, 0x00, 0x10, 0x01];
        let ccitt_doc = |rows: Option<i64>| {
            let mut parms = dictionary! { "K" => -1, "Columns" => 32 };
            if let Some(rows) = rows {
                parms.set("Rows", rows);
            }
            single_image_document(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 32,
                    "Height" => 8,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 1,
                    "Filter" => "CCITTFaxDecode",
                    "DecodeParms" => parms,
                },
                g4_white.clone(),
                paint_full,
                Dictionary::new(),
            )
            .0
        };
        let ScanRaster::Raster {
            rgb: expected_ccitt,
            compatibility: SampleCompatibility::Exact,
            ..
        } = render_scan_cleanup_raster(&ccitt_doc(Some(8)), scan_request_72()).unwrap()
        else {
            panic!("expected exact CCITT /Rows 8 raster");
        };
        for rows in [Some(0), None] {
            match render_scan_cleanup_raster(&ccitt_doc(rows), scan_request_72()).unwrap() {
                ScanRaster::Raster {
                    rgb,
                    compatibility: SampleCompatibility::Exact,
                    ..
                } => assert_eq!(rgb, expected_ccitt),
                other => panic!("expected exact CCITT /Rows {rows:?} raster, got {other:?}"),
            }
        }

        // Flate + ASCIIHex + CCITT chain with paired DecodeParms.
        // `Stream::compress` leaves data this short as it is.
        let mut flate_g4 =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut flate_g4, &g4_white).unwrap();
        let hex_flate_g4 = ascii_hex_encode(&flate_g4.finish().unwrap());
        let (chained_ccitt, _) = single_image_document(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 32,
                "Height" => 8,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
                "Filter" => vec![
                    Object::Name(b"ASCIIHexDecode".to_vec()),
                    Object::Name(b"FlateDecode".to_vec()),
                    Object::Name(b"CCITTFaxDecode".to_vec()),
                ],
                "DecodeParms" => vec![
                    Object::Null,
                    Object::Null,
                    dictionary! { "K" => -1, "Columns" => 32, "Rows" => 0 }.into(),
                ],
            },
            hex_flate_g4,
            paint_full,
            Dictionary::new(),
        );
        match render_scan_cleanup_raster(&chained_ccitt, scan_request_72()).unwrap() {
            ScanRaster::Raster {
                rgb,
                compatibility: SampleCompatibility::Exact,
                ..
            } => assert_eq!(rgb, expected_ccitt),
            other => panic!("expected exact chained CCITT raster, got {other:?}"),
        }

        // [/FlateDecode /DCTDecode] and [/ASCII85Decode /DCTDecode] match direct /DCTDecode.
        let red_jpeg = encode_solid_red_jpeg_16x16();
        let (direct_dct, _) = single_image_document(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 16,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            },
            red_jpeg.clone(),
            paint_full,
            Dictionary::new(),
        );
        let ScanRaster::Raster {
            rgb: expected_dct, ..
        } = render_scan_cleanup_raster(&direct_dct, scan_request_72()).unwrap()
        else {
            panic!("expected direct DCT raster");
        };

        let mut flate_dct_stream = Stream::new(Dictionary::new(), red_jpeg.clone());
        flate_dct_stream.compress().unwrap();
        let (flate_dct, _) = single_image_document(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 16,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => vec![
                    Object::Name(b"FlateDecode".to_vec()),
                    Object::Name(b"DCTDecode".to_vec()),
                ],
            },
            flate_dct_stream.content,
            paint_full,
            Dictionary::new(),
        );
        match render_scan_cleanup_raster(&flate_dct, scan_request_72()).unwrap() {
            ScanRaster::Raster { rgb, .. } => assert_eq!(rgb, expected_dct),
            other => panic!("expected Flate+DCT raster, got {other:?}"),
        }

        let (a85_dct, _) = single_image_document(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 16,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => vec![
                    Object::Name(b"ASCII85Decode".to_vec()),
                    Object::Name(b"DCTDecode".to_vec()),
                ],
            },
            ascii85_encode(&red_jpeg),
            paint_full,
            Dictionary::new(),
        );
        match render_scan_cleanup_raster(&a85_dct, scan_request_72()).unwrap() {
            ScanRaster::Raster { rgb, .. } => assert_eq!(rgb, expected_dct),
            other => panic!("expected ASCII85+DCT raster, got {other:?}"),
        }

        // Mismatched DecodeParms array length and excessive transport depth fall back cleanly.
        let (mismatched_parms, _) = single_image_document(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 16,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => vec![
                    Object::Name(b"ASCII85Decode".to_vec()),
                    Object::Name(b"DCTDecode".to_vec()),
                ],
                "DecodeParms" => vec![Object::Null],
            },
            ascii85_encode(&red_jpeg),
            paint_full,
            Dictionary::new(),
        );
        assert!(matches!(
            render_scan_cleanup_raster(&mismatched_parms, scan_request_72()),
            Ok(ScanRaster::Unsupported("image filter is not supported"))
        ));

        let (too_deep, _) = single_image_document(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
                "Filter" => vec![Object::Name(b"FlateDecode".to_vec()); MAX_TRANSPORT_FILTER_STAGES + 1],
            },
            vec![0u8],
            paint_full,
            Dictionary::new(),
        );
        assert!(matches!(
            render_scan_cleanup_raster(&too_deep, scan_request_72()),
            Ok(ScanRaster::Unsupported("image filter is not supported"))
        ));

        // JBIG2Globals (L-74b) stays unsupported.
        let (mut jbig2_globals, _) = single_image_document(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 9,
                "Height" => 7,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
                "Filter" => "JBIG2Decode",
            },
            vec![0u8; 8],
            paint_full,
            Dictionary::new(),
        );
        let globals_id = jbig2_globals.add_object(Stream::new(Dictionary::new(), vec![0u8; 4]));
        for object in jbig2_globals.objects.values_mut() {
            if let Ok(stream) = object.as_stream_mut() {
                if stream.dict.get(b"Subtype").and_then(Object::as_name).ok()
                    == Some(b"Image".as_slice())
                {
                    stream
                        .dict
                        .set("DecodeParms", dictionary! { "JBIG2Globals" => globals_id });
                }
            }
        }
        assert!(matches!(
            render_scan_cleanup_raster(&jbig2_globals, scan_request_72()),
            Ok(ScanRaster::Unsupported("image filter is not supported"))
        ));
    }

    #[test]
    fn i1_range_backed_inventory_never_reads_image_samples_and_reuses_session() {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let bg_payload = vec![0xA5u8; 512 * 1024];
        let fg_payload = vec![0x5Au8; 512 * 1024];
        let mask_payload = vec![0x3Cu8; 256 * 1024];

        let mask_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1200,
                "Height" => 1800,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
                "Filter" => "JBIG2Decode",
                "Decode" => vec![1.into(), 0.into()],
            },
            mask_payload.clone(),
        ));
        let fg_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1200,
                "Height" => 1800,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
                "SMask" => mask_id,
            },
            fg_payload.clone(),
        ));
        let bg_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 400,
                "Height" => 600,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
            },
            bg_payload.clone(),
        ));
        let content1 = document.add_object(Stream::new(
            Dictionary::new(),
            b"q 288 0 0 432 0 0 cm /Bg Do Q q 288 0 0 432 0 0 cm /Fg Do Q".to_vec(),
        ));
        let page1 = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 288.into(), 432.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Bg" => bg_id, "Fg" => fg_id } },
            "Contents" => content1,
        });
        let page2 = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 288.into(), 432.into()],
            "Resources" => Dictionary::new(),
        });
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page1.into(), page2.into()],
                "Count" => 2,
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();

        // Locate payload byte spans in the serialized PDF and wrap bytes in a
        // guard ByteSource that panics if any inventory read touches image data.
        let find_span = |needle: &[u8]| -> (u64, u64) {
            let start = bytes
                .windows(needle.len())
                .position(|window| window == needle)
                .expect("payload present in saved PDF") as u64;
            (start, start + needle.len() as u64)
        };
        let forbidden = vec![
            find_span(&bg_payload),
            find_span(&fg_payload),
            find_span(&mask_payload),
        ];

        struct GuardedSource {
            bytes: Vec<u8>,
            forbidden: Vec<(u64, u64)>,
        }
        impl ByteSource for GuardedSource {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                let end = offset + buffer.len() as u64;
                for &(f_start, f_end) in &self.forbidden {
                    // Allow header/dictionary parse windows (4 KiB) near the start and
                    // the 64 KiB startxref tail window at the end of the file; the
                    // interior image payload must remain completely unread during I1.
                    let mid_start = f_start + 8_192;
                    let mid_end = f_end - 70_000;
                    assert!(
                        end <= mid_start || offset >= mid_end,
                        "I1 inventory unexpectedly read image sample bytes [{offset}..{end}) overlapping [{mid_start}..{mid_end})"
                    );
                }
                self.bytes.as_slice().read_at(offset, buffer)
            }
            fn copy_range(
                &self,
                offset: u64,
                len: u64,
                output: &mut impl Write,
            ) -> std::io::Result<()> {
                self.bytes.as_slice().copy_range(offset, len, output)
            }
        }

        let len = bytes.len() as u64;
        crate::reset_source_pdf_open_count();
        let mut session = ScanCleanupSourceSession::open(
            GuardedSource {
                bytes: bytes.clone(),
                forbidden,
            },
            len,
        )
        .unwrap();
        assert_eq!(crate::source_pdf_open_count(), 1);
        assert_eq!(session.source_len(), len);

        let window1: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_range_session(&mut session, 1, 1).unwrap(),
        )
        .unwrap();
        let window2: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_range_session(&mut session, 2, 10).unwrap(),
        )
        .unwrap();
        assert_eq!(crate::source_pdf_open_count(), 1);
        assert_eq!(session.source_len(), len);
        assert_eq!(window1["pageCount"], 2);
        assert_eq!(window2["pageCount"], 2);
        assert_eq!(window1["pages"].as_array().unwrap().len(), 1);
        assert_eq!(window2["pages"].as_array().unwrap().len(), 1);

        let uses = window1["pages"][0]["rasterUses"].as_array().unwrap();
        assert_eq!(uses.len(), 3);
        assert_eq!(uses[0]["kind"], "image");
        assert_eq!(uses[0]["encoding"], "jpx");
        assert_eq!(uses[0]["actualObjectNumber"], bg_id.0);
        assert_eq!(uses[0]["streamLength"], bg_payload.len() as u64);
        assert_eq!(uses[0]["xPpi"], 100);
        assert_eq!(uses[1]["kind"], "image");
        assert_eq!(uses[1]["actualObjectNumber"], fg_id.0);
        assert_eq!(uses[1]["xPpi"], 300);
        assert_eq!(uses[2]["kind"], "smask");
        assert_eq!(uses[2]["objectNumber"], fg_id.0);
        assert_eq!(uses[2]["actualObjectNumber"], mask_id.0);
        assert_eq!(uses[2]["encoding"], "jbig2");
        assert_eq!(uses[2]["decodePolarity"], "inverted");
        assert_eq!(uses[2]["hasJbig2Globals"], false);
        assert_eq!(uses[2]["streamLength"], mask_payload.len() as u64);
        assert_eq!(uses[2]["imageOrdinal"], 2);

        // I2: extract verified raw JPX background, JPX foreground, and JBIG2 smask.
        let mut extracted_bg = Vec::new();
        let bg_outcome = extract_mrc_layer_from_source(
            bytes.as_slice(),
            len,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "role": "background",
                "objectNumber": bg_id.0,
                "generationNumber": 0,
                "expectedFilter": "JPXDecode",
                "expectedWidthPx": 400,
                "expectedHeightPx": 600,
                "expectedBitsPerComponent": 8,
                "expectedStreamLength": bg_payload.len(),
                "expectedPlacement": [288.0, 0.0, 0.0, 432.0, 0.0, 0.0],
            }))
            .unwrap(),
            &mut extracted_bg,
        )
        .unwrap();
        assert_eq!(extracted_bg, bg_payload);
        let ExtractMrcLayerOutcome::Extracted(bg_report) = bg_outcome else {
            panic!("expected extracted background, got {bg_outcome:?}");
        };
        assert_eq!(bg_report.byte_length, bg_payload.len() as u64);

        let mut extracted_mask = Vec::new();
        let mask_outcome = extract_mrc_layer_from_source(
            bytes.as_slice(),
            len,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "role": "selectionMask",
                "objectNumber": mask_id.0,
                "generationNumber": 0,
                "expectedFilter": "JBIG2Decode",
                "expectedWidthPx": 1200,
                "expectedHeightPx": 1800,
                "expectedBitsPerComponent": 1,
                "expectedStreamLength": mask_payload.len(),
                "parentObjectNumber": fg_id.0,
                "parentGenerationNumber": 0,
                "expectedDecodePolarity": "inverted",
            }))
            .unwrap(),
            &mut extracted_mask,
        )
        .unwrap();
        assert_eq!(extracted_mask, mask_payload);
        let ExtractMrcLayerOutcome::Extracted(mask_report) = mask_outcome else {
            panic!("expected extracted mask, got {mask_outcome:?}");
        };
        assert_eq!(mask_report.decode_polarity, Some("inverted"));

        // Reject wrong parent, wrong length, wrong polarity, and non-matching page.
        let mut bad_out = Vec::new();
        assert!(extract_mrc_layer_from_source(
            bytes.as_slice(),
            len,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "role": "selectionMask",
                "objectNumber": mask_id.0,
                "generationNumber": 0,
                "expectedFilter": "JBIG2Decode",
                "expectedWidthPx": 1200,
                "expectedHeightPx": 1800,
                "expectedBitsPerComponent": 1,
                "expectedStreamLength": mask_payload.len(),
                "parentObjectNumber": bg_id.0,
                "parentGenerationNumber": 0,
                "expectedDecodePolarity": "inverted",
            }))
            .unwrap(),
            &mut bad_out,
        )
        .is_err());
        assert!(bad_out.is_empty());

        assert!(extract_mrc_layer_from_source(
            bytes.as_slice(),
            len,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "role": "background",
                "objectNumber": bg_id.0,
                "generationNumber": 0,
                "expectedFilter": "JPXDecode",
                "expectedWidthPx": 400,
                "expectedHeightPx": 600,
                "expectedBitsPerComponent": 8,
                "expectedStreamLength": bg_payload.len() + 1,
            }))
            .unwrap(),
            &mut bad_out,
        )
        .is_err());
        assert!(bad_out.is_empty());
    }

    #[test]
    fn i2_rejects_transport_wrapped_filters_and_jbig2_globals() {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let globals_id = document.add_object(Stream::new(Dictionary::new(), b"GLOBALS".to_vec()));
        let mask_with_globals = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 100,
                "Height" => 100,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
                "Filter" => "JBIG2Decode",
                "DecodeParms" => dictionary! { "JBIG2Globals" => globals_id },
            },
            b"JBIG2-NEEDS-GLOBALS".to_vec(),
        ));
        let wrapped_fg = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 100,
                "Height" => 100,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => vec![Object::Name(b"FlateDecode".to_vec()), Object::Name(b"JPXDecode".to_vec())],
                "SMask" => mask_with_globals,
            },
            b"WRAPPED-JPX".to_vec(),
        ));
        let content_id = document.add_object(Stream::new(
            Dictionary::new(),
            b"q 72 0 0 72 0 0 cm /Fg Do Q".to_vec(),
        ));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Fg" => wrapped_fg } },
            "Contents" => content_id,
        });
        document.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let catalog_id =
            document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        let len = bytes.len() as u64;

        let inspected: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(bytes.as_slice(), len, &[1]).unwrap(),
        )
        .unwrap();
        let uses = inspected["pages"][0]["rasterUses"].as_array().unwrap();
        assert_eq!(
            uses[0]["filters"],
            serde_json::json!(["FlateDecode", "JPXDecode"])
        );
        assert_eq!(uses[1]["hasJbig2Globals"], true);

        let mut out = Vec::new();
        assert!(extract_mrc_layer_from_source(
            bytes.as_slice(),
            len,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "role": "foreground",
                "objectNumber": wrapped_fg.0,
                "generationNumber": 0,
                "expectedFilter": "JPXDecode",
                "expectedWidthPx": 100,
                "expectedHeightPx": 100,
                "expectedBitsPerComponent": 8,
                "expectedStreamLength": b"WRAPPED-JPX".len(),
            }))
            .unwrap(),
            &mut out,
        )
        .is_err());
        let globals_outcome = extract_mrc_layer_from_source(
            bytes.as_slice(),
            len,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "role": "selectionMask",
                "objectNumber": mask_with_globals.0,
                "generationNumber": 0,
                "expectedFilter": "JBIG2Decode",
                "expectedWidthPx": 100,
                "expectedHeightPx": 100,
                "expectedBitsPerComponent": 1,
                "expectedStreamLength": b"JBIG2-NEEDS-GLOBALS".len(),
                "parentObjectNumber": wrapped_fg.0,
                "parentGenerationNumber": 0,
            }))
            .unwrap(),
            &mut out,
        )
        .unwrap();
        assert_eq!(
            globals_outcome,
            ExtractMrcLayerOutcome::Unsupported {
                reason: "jbig2-globals"
            }
        );
        assert!(out.is_empty());
    }

    #[test]
    fn i1_inspects_valid_pdf_with_xref_beyond_4gib_without_reading_padding() {
        // Construct a valid PDF with a 4.1 GiB virtual unreferenced padding
        // gap before the page, image, and xref table so 64-bit offsets > u32::MAX
        // are exercised cleanly.
        const PAD_START: u64 = 15;
        const PAD_LEN: u64 = (1_u64 << 32) + 4096;
        const TAIL_BASE: u64 = PAD_START + PAD_LEN;

        let mut header = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
        assert_eq!(header.len() as u64, PAD_START);
        let mut tail = Vec::new();
        let mut offsets = Vec::new();
        let push_obj = |tail: &mut Vec<u8>, offsets: &mut Vec<u64>, body: &[u8]| {
            offsets.push(TAIL_BASE + tail.len() as u64);
            tail.extend_from_slice(body);
        };
        push_obj(
            &mut tail,
            &mut offsets,
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
        );
        push_obj(
            &mut tail,
            &mut offsets,
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
        );
        push_obj(
            &mut tail,
            &mut offsets,
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 216] /Resources << /XObject << /Im 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        );
        push_obj(
            &mut tail,
            &mut offsets,
            b"4 0 obj\n<< /Type /XObject /Subtype /Image /Width 600 /Height 900 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode /Length 12 >>\nstream\nJP2-LARGE-OK\nendstream\nendobj\n",
        );
        let content = b"q 144 0 0 216 0 0 cm /Im Do Q";
        push_obj(
            &mut tail,
            &mut offsets,
            format!(
                "5 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n",
                content.len(),
                std::str::from_utf8(content).unwrap()
            )
            .as_bytes(),
        );
        let xref_offset = TAIL_BASE + tail.len() as u64;
        tail.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for off in offsets {
            tail.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        tail.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
                .as_bytes(),
        );
        let total_len = TAIL_BASE + tail.len() as u64;
        assert!(xref_offset > u64::from(u32::MAX));

        struct SparseLargePdf {
            header: Vec<u8>,
            tail_base: u64,
            tail: Vec<u8>,
        }
        impl ByteSource for SparseLargePdf {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                let end = offset + buffer.len() as u64;
                if end <= self.header.len() as u64 {
                    buffer.copy_from_slice(&self.header[offset as usize..end as usize]);
                    return Ok(());
                }
                if offset >= self.tail_base && end <= self.tail_base + self.tail.len() as u64 {
                    let rel = (offset - self.tail_base) as usize;
                    buffer.copy_from_slice(&self.tail[rel..rel + buffer.len()]);
                    return Ok(());
                }
                for (idx, byte) in buffer.iter_mut().enumerate() {
                    let pos = offset + idx as u64;
                    *byte = if pos < self.header.len() as u64 {
                        self.header[pos as usize]
                    } else if pos >= self.tail_base && pos < self.tail_base + self.tail.len() as u64
                    {
                        self.tail[(pos - self.tail_base) as usize]
                    } else {
                        b' '
                    };
                }
                Ok(())
            }
            fn copy_range(
                &self,
                offset: u64,
                len: u64,
                output: &mut impl Write,
            ) -> std::io::Result<()> {
                let mut buf = vec![0u8; len as usize];
                self.read_at(offset, &mut buf)?;
                output.write_all(&buf)
            }
        }

        let sparse = SparseLargePdf {
            header: std::mem::take(&mut header),
            tail_base: TAIL_BASE,
            tail,
        };
        let inspected: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(&sparse, total_len, &[1]).unwrap(),
        )
        .unwrap();
        assert_eq!(inspected["pageCount"], 1);
        assert_eq!(inspected["pages"][0]["rasterInventoryComplete"], true);
        let uses = inspected["pages"][0]["rasterUses"].as_array().unwrap();
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0]["widthPx"], 600);
        assert_eq!(uses[0]["heightPx"], 900);
        assert_eq!(uses[0]["xPpi"], 300);
        assert_eq!(uses[0]["yPpi"], 300);
        assert_eq!(uses[0]["streamLength"], 12);

        let mut extracted = Vec::new();
        extract_mrc_layer_from_source(
            &sparse,
            total_len,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "role": "foreground",
                "objectNumber": 4,
                "generationNumber": 0,
                "expectedFilter": "JPXDecode",
                "expectedWidthPx": 600,
                "expectedHeightPx": 900,
                "expectedBitsPerComponent": 8,
                "expectedStreamLength": 12,
            }))
            .unwrap(),
            &mut extracted,
        )
        .unwrap();
        assert_eq!(extracted, b"JP2-LARGE-OK");
    }

    #[test]
    fn inspect_scan_cleanup_marks_extgstate_smask_group_incomplete() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 300,
                "Height" => 300,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0x7f; 64],
        ));
        let group_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
                "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceGray" },
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImMask" => Object::Reference(image_id) },
                },
            },
            b"q 72 0 0 72 0 0 cm /ImMask Do Q\n".to_vec(),
        ));
        let smask_dict_id = doc.add_object(dictionary! {
            "Type" => "Mask",
            "S" => "Luminosity",
            "G" => Object::Reference(group_form_id),
        });
        let gs_with_smask_id = doc.add_object(dictionary! {
            "Type" => "ExtGState",
            "SMask" => Object::Reference(smask_dict_id),
        });
        let gs_none_id = doc.add_object(dictionary! {
            "Type" => "ExtGState",
            "SMask" => "None",
        });

        let contents_smask = doc.add_object(Stream::new(
            dictionary! {},
            b"q /GS1 gs 0 0 72 72 re f Q\n".to_vec(),
        ));
        let page1_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
            "Resources" => dictionary! {
                "ExtGState" => dictionary! { "GS1" => Object::Reference(gs_with_smask_id) },
            },
            "Contents" => Object::Reference(contents_smask),
        });

        let contents_none = doc.add_object(Stream::new(
            dictionary! {},
            b"q /GS0 gs 0 0 72 72 re f Q\n".to_vec(),
        ));
        let page2_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
            "Resources" => dictionary! {
                "ExtGState" => dictionary! { "GS0" => Object::Reference(gs_none_id) },
            },
            "Contents" => Object::Reference(contents_none),
        });

        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page1_id), Object::Reference(page2_id)],
                "Count" => 2,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => Object::Reference(pages_id),
        });
        doc.trailer.set("Root", Object::Reference(catalog_id));
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let inspected: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(bytes.as_slice(), bytes.len() as u64, &[]).unwrap(),
        )
        .unwrap();
        assert_eq!(inspected["pageCount"], 2);
        assert_eq!(inspected["pages"][0]["rasterInventoryComplete"], true);
        let p0_uses = inspected["pages"][0]["rasterUses"].as_array().unwrap();
        assert_eq!(p0_uses.len(), 1);
        assert_eq!(p0_uses[0]["actualObjectNumber"], image_id.0);
        assert_eq!(p0_uses[0]["widthPx"], 300);
        assert_eq!(p0_uses[0]["heightPx"], 300);
        assert_eq!(p0_uses[0]["inSoftMaskGroup"], true);
        assert_eq!(inspected["pages"][1]["rasterInventoryComplete"], true);
        assert_eq!(
            inspected["pages"][1]["rasterUses"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn inspect_scan_cleanup_ignores_extgstate_smask_confined_to_hidden_ocg() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let visible_image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 200,
                "Height" => 200,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            vec![0x33; 64],
        ));
        let mask_image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 300,
                "Height" => 300,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0x7f; 64],
        ));
        let group_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
                "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceGray" },
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImMask" => Object::Reference(mask_image_id) },
                },
            },
            b"q 72 0 0 72 0 0 cm /ImMask Do Q\n".to_vec(),
        ));
        let smask_dict_id = doc.add_object(dictionary! {
            "Type" => "Mask",
            "S" => "Luminosity",
            "G" => Object::Reference(group_form_id),
        });
        let gs_with_smask_id = doc.add_object(dictionary! {
            "Type" => "ExtGState",
            "SMask" => Object::Reference(smask_dict_id),
        });
        let gs_null_smask_id = doc.add_object(dictionary! {
            "Type" => "ExtGState",
            "SMask" => Object::Null,
        });
        let off_ocg_id = doc.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("HiddenSoftMaskLayer"),
        });

        // Page 1: one visible image + `q /S gs ... Q` completely confined inside an OFF OCG -> complete with 1 image row.
        let page1_contents = doc.add_object(Stream::new(
            dictionary! {},
            b"q 72 0 0 72 0 0 cm /ImVis Do Q\n/OC /HiddenLayer BDC q /S gs 0 0 72 72 re f Q EMC\n"
                .to_vec(),
        ));
        let page1_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "ImVis" => Object::Reference(visible_image_id) },
                "ExtGState" => dictionary! { "S" => Object::Reference(gs_with_smask_id) },
                "Properties" => dictionary! { "HiddenLayer" => Object::Reference(off_ocg_id) },
            },
            "Contents" => Object::Reference(page1_contents),
        });

        // Page 2: `/S gs` inside OFF OCG leaks out of `EMC` without `Q` -> must mark incomplete.
        let page2_contents = doc.add_object(Stream::new(
            dictionary! {},
            b"/OC /HiddenLayer BDC /S gs EMC q 72 0 0 72 0 0 cm /ImVis Do Q\n".to_vec(),
        ));
        let page2_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "ImVis" => Object::Reference(visible_image_id) },
                "ExtGState" => dictionary! { "S" => Object::Reference(gs_with_smask_id) },
                "Properties" => dictionary! { "HiddenLayer" => Object::Reference(off_ocg_id) },
            },
            "Contents" => Object::Reference(page2_contents),
        });

        // Page 3 (N2): `q /OC /HiddenLayer BDC /S gs /ImVis Do EMC Q` restores state before visible paint -> complete.
        let page3_contents = doc.add_object(Stream::new(
            dictionary! {},
            b"q /OC /HiddenLayer BDC /S gs /ImVis Do EMC Q q 72 0 0 72 0 0 cm /ImVis Do Q\n"
                .to_vec(),
        ));
        let page3_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "ImVis" => Object::Reference(visible_image_id) },
                "ExtGState" => dictionary! { "S" => Object::Reference(gs_with_smask_id) },
                "Properties" => dictionary! { "HiddenLayer" => Object::Reference(off_ocg_id) },
            },
            "Contents" => Object::Reference(page3_contents),
        });

        // Page 4 (N3): `/Z gs` has `/SMask null` (equivalent to absent) so prior `/S gs` remains active -> incomplete.
        let page4_contents = doc.add_object(Stream::new(
            dictionary! {},
            b"/OC /HiddenLayer BDC /S gs /Z gs EMC q 72 0 0 72 0 0 cm /ImVis Do Q\n".to_vec(),
        ));
        let page4_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "ImVis" => Object::Reference(visible_image_id) },
                "ExtGState" => dictionary! {
                    "S" => Object::Reference(gs_with_smask_id),
                    "Z" => Object::Reference(gs_null_smask_id),
                },
                "Properties" => dictionary! { "HiddenLayer" => Object::Reference(off_ocg_id) },
            },
            "Contents" => Object::Reference(page4_contents),
        });

        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![
                    Object::Reference(page1_id),
                    Object::Reference(page2_id),
                    Object::Reference(page3_id),
                    Object::Reference(page4_id),
                ],
                "Count" => 4,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => Object::Reference(pages_id),
            "OCProperties" => dictionary! {
                "OCGs" => vec![Object::Reference(off_ocg_id)],
                "D" => dictionary! {
                    "BaseState" => "ON",
                    "OFF" => vec![Object::Reference(off_ocg_id)],
                },
            },
        });
        doc.trailer.set("Root", Object::Reference(catalog_id));
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let inspected: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(bytes.as_slice(), bytes.len() as u64, &[]).unwrap(),
        )
        .unwrap();
        assert_eq!(inspected["pageCount"], 4);
        assert_eq!(inspected["pages"][0]["rasterInventoryComplete"], true);
        assert_eq!(
            inspected["pages"][0]["rasterUses"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(inspected["pages"][0]["rasterUses"][0]["widthPx"], 200);
        // Page 2: `/S gs` leaks past `EMC` to visible `/ImVis Do`, so the group Form is walked once in paint order before `/ImVis`.
        assert_eq!(inspected["pages"][1]["rasterInventoryComplete"], true);
        let p2_uses = inspected["pages"][1]["rasterUses"].as_array().unwrap();
        assert_eq!(p2_uses.len(), 2);
        assert_eq!(p2_uses[0]["actualObjectNumber"], mask_image_id.0);
        assert_eq!(p2_uses[0]["inSoftMaskGroup"], true);
        assert_eq!(p2_uses[1]["actualObjectNumber"], visible_image_id.0);
        // Page 3: `Q` confines `/S gs` to hidden content -> only `/ImVis`.
        assert_eq!(inspected["pages"][2]["rasterInventoryComplete"], true);
        assert_eq!(
            inspected["pages"][2]["rasterUses"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        // Page 4: `/Z gs` with `/SMask null` resets the hidden `/S gs` before `EMC` -> only `/ImVis`.
        assert_eq!(inspected["pages"][3]["rasterInventoryComplete"], true);
        let p4_uses = inspected["pages"][3]["rasterUses"].as_array().unwrap();
        assert_eq!(p4_uses.len(), 1);
        assert_eq!(p4_uses[0]["actualObjectNumber"], visible_image_id.0);
    }

    #[test]
    fn inspect_scan_cleanup_resolves_indirect_xobject_subtype() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let subtype_name_id = doc.add_object(Object::Name(b"Image".to_vec()));
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => Object::Reference(subtype_name_id),
                "Width" => 300,
                "Height" => 300,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
            },
            b"JP2-INDIRECT-SUBTYPE".to_vec(),
        ));
        let contents_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 72 0 0 72 0 0 cm /Im0 Do Q\n".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im0" => Object::Reference(image_id) },
            },
            "Contents" => Object::Reference(contents_id),
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => Object::Reference(pages_id),
        });
        doc.trailer.set("Root", Object::Reference(catalog_id));
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let inspected: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(bytes.as_slice(), bytes.len() as u64, &[1]).unwrap(),
        )
        .unwrap();
        assert_eq!(inspected["pageCount"], 1);
        assert_eq!(inspected["pages"][0]["rasterInventoryComplete"], true);
        let uses = inspected["pages"][0]["rasterUses"].as_array().unwrap();
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0]["kind"], "image");
        assert_eq!(uses[0]["widthPx"], 300);
        assert_eq!(uses[0]["heightPx"], 300);
        assert_eq!(uses[0]["xPpi"], 300);
        assert_eq!(uses[0]["yPpi"], 300);
        assert_eq!(uses[0]["objectNumber"], image_id.0);
        assert_eq!(uses[0]["encoding"], "jpx");
        assert_eq!(uses[0]["streamLength"], 20);
    }

    #[test]
    fn scan_cleanup_session_declines_encrypted_pdf_at_trailer_without_reading_samples() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let sample_payload = vec![0x3c; 512 * 1024];
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 600,
                "Height" => 900,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
            },
            sample_payload.clone(),
        ));
        let contents_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 144 0 0 216 0 0 cm /Im0 Do Q\n".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![0.into(), 0.into(), 144.into(), 216.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im0" => Object::Reference(image_id) },
            },
            "Contents" => Object::Reference(contents_id),
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => Object::Reference(pages_id),
        });
        doc.trailer.set("Root", Object::Reference(catalog_id));
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal("encrypted-scan-cleanup-test-id"),
                Object::string_literal("encrypted-scan-cleanup-test-id"),
            ]),
        );

        let encryption_state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V2 {
            document: &doc,
            owner_password: "owner-secret",
            user_password: "",
            key_length: 128,
            permissions: lopdf::Permissions::all(),
        })
        .expect("build empty-user-password encryption state");
        doc.encrypt(&encryption_state)
            .expect("encrypt fixture with empty user password");
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        // Locate the encrypted image stream payload interior using its stream marker.
        let stream_marker = b"stream\n";
        let image_header = format!("{} 0 obj", image_id.0).into_bytes();
        let header_offset = bytes
            .windows(image_header.len())
            .position(|window| window == image_header.as_slice())
            .expect("locate image object header");
        let stream_start = header_offset
            + bytes[header_offset..]
                .windows(stream_marker.len())
                .position(|window| window == stream_marker.as_slice())
                .expect("locate image stream start")
            + stream_marker.len();
        let guarded_start = (stream_start + 8_192) as u64;
        // Leave >64 KiB at the end of the file so Reader::index() tail scanning
        // for startxref/trailer never touches the guarded interior of the image stream.
        let guarded_end = (stream_start + sample_payload.len() - 70_000) as u64;
        assert!(guarded_end > guarded_start);

        struct GuardedEncryptedSource<'a> {
            bytes: &'a [u8],
            guarded_start: u64,
            guarded_end: u64,
            guarded_reads: std::cell::Cell<usize>,
        }
        impl ByteSource for &GuardedEncryptedSource<'_> {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                let end = offset + buffer.len() as u64;
                if offset < self.guarded_end && end > self.guarded_start {
                    self.guarded_reads.set(self.guarded_reads.get() + 1);
                    return Err(std::io::Error::other(format!(
                        "unexpected read inside encrypted image stream {offset}..{end}"
                    )));
                }
                buffer.copy_from_slice(&self.bytes[offset as usize..end as usize]);
                Ok(())
            }
            fn copy_range(
                &self,
                offset: u64,
                len: u64,
                output: &mut impl Write,
            ) -> std::io::Result<()> {
                let mut buf = vec![0u8; len as usize];
                self.read_at(offset, &mut buf)?;
                output.write_all(&buf)
            }
        }

        let source = GuardedEncryptedSource {
            bytes: &bytes,
            guarded_start,
            guarded_end,
            guarded_reads: std::cell::Cell::new(0),
        };

        let i1_err = inspect_scan_cleanup_pdf_source(&source, bytes.len() as u64, &[1])
            .expect_err("I1 must decline encrypted PDF at trailer");
        assert_eq!(
            i1_err
                .downcast_ref::<crate::NativeError>()
                .map(|error| error.code),
            Some(NativeErrorCode::Encrypted)
        );
        assert_eq!(source.guarded_reads.get(), 0);

        let mut extracted = Vec::new();
        let i2_err = extract_mrc_layer_from_source(
            &source,
            bytes.len() as u64,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "role": "foreground",
                "objectNumber": image_id.0,
                "generationNumber": 0,
                "expectedFilter": "JPXDecode",
                "expectedWidthPx": 600,
                "expectedHeightPx": 900,
                "expectedBitsPerComponent": 8,
                "expectedStreamLength": sample_payload.len(),
            }))
            .unwrap(),
            &mut extracted,
        )
        .expect_err("I2 must decline encrypted PDF at trailer");
        assert_eq!(
            i2_err
                .downcast_ref::<crate::NativeError>()
                .map(|error| error.code),
            Some(NativeErrorCode::Encrypted)
        );
        assert!(extracted.is_empty());
        assert_eq!(source.guarded_reads.get(), 0);

        let i3_err = extract_mrc_decoded_source(
            &source,
            bytes.len() as u64,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "layer": "selectionMask",
            }))
            .unwrap(),
            &mut extracted,
        )
        .expect_err("I3 must decline encrypted PDF at trailer");
        assert_eq!(
            i3_err
                .downcast_ref::<crate::NativeError>()
                .map(|error| error.code),
            Some(NativeErrorCode::Encrypted)
        );
        assert!(extracted.is_empty());
        assert_eq!(source.guarded_reads.get(), 0);

        let op47_err = render_scan_cleanup_raster_source(
            &source,
            bytes.len() as u64,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "dpi": 72.0,
                "renderBox": "cropBox",
                "includeAnnotations": false,
                "maxPixels": 1_000_000,
            }))
            .unwrap(),
            &mut extracted,
        )
        .expect_err("Op 47 must decline encrypted PDF at trailer");
        assert_eq!(
            op47_err
                .downcast_ref::<crate::NativeError>()
                .map(|error| error.code),
            Some(NativeErrorCode::Encrypted)
        );
        assert!(extracted.is_empty());
        assert_eq!(source.guarded_reads.get(), 0);
    }

    #[test]
    fn extgstate_smask_groups_match_pdfimages_semantics_and_leave_image_samples_unread() {
        let make_group_pdf = |content: &[u8],
                              subtype_name: &str,
                              indirect_g: bool,
                              form_matrix: Option<[i64; 6]>| {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let mut sample_marker = vec![0xA5u8; 256 * 1024];
            sample_marker[..32].copy_from_slice(b"UNREAD-EXTGSTATE-GROUP-SAMPLES!!");
            let img_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 3,
                    "Height" => 2,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                sample_marker.clone(),
            ));
            let mut form_dict = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 96.into(), 80.into()],
                "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceGray" },
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Im" => Object::Reference(img_id) },
                },
            };
            if let Some(m) = form_matrix {
                form_dict.set(
                    "Matrix",
                    m.into_iter().map(Object::Integer).collect::<Vec<_>>(),
                );
            }
            let form_id = doc.add_object(Stream::new(
                form_dict,
                b"q 96 0 0 80 0 0 cm /Im Do Q".to_vec(),
            ));
            let g_ref = if indirect_g {
                doc.add_object(Object::Reference(form_id))
            } else {
                form_id
            };
            let smask_dict_id = doc.add_object(dictionary! {
                "Type" => "Mask",
                "S" => subtype_name,
                "G" => Object::Reference(g_ref),
            });
            let gs_id = doc.add_object(dictionary! {
                "Type" => "ExtGState",
                "SMask" => Object::Reference(smask_dict_id),
            });
            let gs_none_id = doc.add_object(dictionary! {
                "Type" => "ExtGState",
                "SMask" => "None",
            });
            let gs_null_id = doc.add_object(dictionary! {
                "Type" => "ExtGState",
                "SMask" => Object::Null,
            });
            let content_id = doc.add_object(Stream::new(Dictionary::new(), content.to_vec()));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => Object::Reference(pages_id),
                "MediaBox" => vec![0.into(), 0.into(), 96.into(), 80.into()],
                "Resources" => dictionary! {
                    "ExtGState" => dictionary! {
                        "S" => Object::Reference(gs_id),
                        "N" => Object::Reference(gs_none_id),
                        "Z" => Object::Reference(gs_null_id),
                    },
                },
                "Contents" => Object::Reference(content_id),
            });
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            (bytes, img_id.0, sample_marker)
        };

        struct GuardedImageSamples<'a> {
            bytes: &'a [u8],
            start: u64,
            end: u64,
            reads: std::cell::Cell<usize>,
        }
        impl ByteSource for &GuardedImageSamples<'_> {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                let req_end = offset.saturating_add(buffer.len() as u64);
                if offset < self.end && req_end > self.start {
                    self.reads.set(self.reads.get() + 1);
                }
                let start = usize::try_from(offset).unwrap();
                buffer.copy_from_slice(&self.bytes[start..start + buffer.len()]);
                Ok(())
            }
            fn copy_range(
                &self,
                offset: u64,
                len: u64,
                output: &mut impl Write,
            ) -> std::io::Result<()> {
                let mut buf = vec![0u8; len as usize];
                self.read_at(offset, &mut buf)?;
                output.write_all(&buf)
            }
        }

        // 1. `q /S gs Q` (no paint) -> once, samples unread!
        let (empty_bytes, img_num, marker) = make_group_pdf(b"q /S gs Q", "Luminosity", true, None);
        let pos = empty_bytes
            .windows(32)
            .position(|w| w == b"UNREAD-EXTGSTATE-GROUP-SAMPLES!!")
            .unwrap() as u64;
        let guarded = GuardedImageSamples {
            bytes: &empty_bytes,
            start: pos + 65_536,
            end: pos + marker.len() as u64 - 65_536,
            reads: std::cell::Cell::new(0),
        };
        let empty_json: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(&guarded, empty_bytes.len() as u64, &[1]).unwrap(),
        )
        .unwrap();
        assert_eq!(guarded.reads.get(), 0, "I1 must never read image samples");
        assert_eq!(empty_json["pages"][0]["rasterInventoryComplete"], true);
        let uses = empty_json["pages"][0]["rasterUses"].as_array().unwrap();
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0]["actualObjectNumber"], img_num);
        assert_eq!(uses[0]["xPpi"], 2);
        assert_eq!(uses[0]["yPpi"], 2);
        assert_eq!(uses[0]["inSoftMaskGroup"], true);

        // 2. Two fills under one `gs` -> once (Alpha subtype).
        let (twice_bytes, img_num, _) = make_group_pdf(
            b"q /S gs 0 0 10 10 re f 20 0 10 10 re f Q",
            "Alpha",
            false,
            None,
        );
        let twice_json: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(
                twice_bytes.as_slice(),
                twice_bytes.len() as u64,
                &[1],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(twice_json["pages"][0]["rasterInventoryComplete"], true);
        assert_eq!(
            twice_json["pages"][0]["rasterUses"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            twice_json["pages"][0]["rasterUses"][0]["actualObjectNumber"],
            img_num
        );

        // 3. `/S gs /S gs` -> twice.
        let (repeat_bytes, _, _) = make_group_pdf(b"q /S gs /S gs Q", "Luminosity", false, None);
        let repeat_json: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(
                repeat_bytes.as_slice(),
                repeat_bytes.len() as u64,
                &[1],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(repeat_json["pages"][0]["rasterInventoryComplete"], true);
        assert_eq!(
            repeat_json["pages"][0]["rasterUses"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // 4. `q 2 0 0 2 0 0 cm /S gs Q` -> xPpi 1, yPpi 0 (0.900), placement [192, 0, 0, 160, 0, 0].
        let (scaled_bytes, _, _) =
            make_group_pdf(b"q 2 0 0 2 0 0 cm /S gs Q", "Luminosity", false, None);
        let scaled_json: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(
                scaled_bytes.as_slice(),
                scaled_bytes.len() as u64,
                &[1],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(scaled_json["pages"][0]["rasterInventoryComplete"], true);
        let scaled_use = &scaled_json["pages"][0]["rasterUses"][0];
        assert_eq!(scaled_use["xPpi"], 1);
        assert_eq!(scaled_use["yPpi"], 0);
        assert_eq!(
            scaled_use["placement"],
            serde_json::json!([192.0, 0.0, 0.0, 160.0, 0.0, 0.0])
        );

        // 5. Transformed Form `/Matrix [2 0 0 2 0 0]` composed onto CTM at `gs`.
        let (mat_bytes, _, _) =
            make_group_pdf(b"q /S gs Q", "Luminosity", false, Some([2, 0, 0, 2, 0, 0]));
        let mat_json: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(mat_bytes.as_slice(), mat_bytes.len() as u64, &[1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(mat_json["pages"][0]["rasterInventoryComplete"], true);
        assert_eq!(mat_json["pages"][0]["rasterUses"][0]["xPpi"], 1);
        assert_eq!(mat_json["pages"][0]["rasterUses"][0]["yPpi"], 0);

        // 6. Malformed `/S /BadSubtype` marks incomplete.
        let (bad_bytes, _, _) = make_group_pdf(b"q /S gs Q", "BadSubtype", false, None);
        let bad_json: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(bad_bytes.as_slice(), bad_bytes.len() as u64, &[1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bad_json["pages"][0]["rasterInventoryComplete"], false);
        assert_eq!(
            bad_json["pages"][0]["rasterInventoryIncompleteReason"],
            "extgstate-smask-group"
        );
    }

    #[test]
    fn i3_extracts_decoded_mrc_planes_normalizes_polarity_and_odd_widths_and_enforces_refusals() {
        use base64::Engine;
        let jp2_bg1 = base64::engine::general_purpose::STANDARD
            .decode(
                "AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAFGanAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAADDAAH/k8P1AwlxPMfwBAjYz+wGBEUewfeBAALwwPvAgAiGwPvAgAnXwPgCgHxgQAJlB8BwMAfGBAgEwPsA4A+MCAGZogPAfMEgPmDADy9kSwy2FrhTVsA+AOAfGFAQMRUOOo+xNsD6QsB8wUAPM/cQlA4+nUXFwHwiwHwigCIcCByRLAMYHkTAOCgHBiFvLVsXwHwiwHwiACIcaOEtLVzhHcARwBEANUkdZq2gCEB7wBHAEYA2oRlnann/2Q==",
            )
            .unwrap();
        let jp2_fg = base64::engine::general_purpose::STANDARD
            .decode(
                "AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAE/anAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAC8AAH/k8D5gQAG0sfeBAMqx9gECCfB8AICwIQIwPvAgAncwPsA4A+MCAJtpwnAfSDgD4AQCP3cBMD4AoA+MCABnwPAfMEgPmDADy9kSwy2FmwnocA+AOAfGFAQMQwOOo+xNsD4wUB8wQAPLw499ufAfAHAfCKAIhwJLAMYHkTAOCgHBiFvLVsXwHwiwHwBgCIcaOEtLVziwBLAEQA2nZXUG2atoAiAZ23AEcARgDahGWdqef/Z",
            )
            .unwrap();
        // Generic JBIG2 checkerboard 16x24 matching Astra's std.pdf / inv.pdf.
        let packed_jbig2: Vec<u8> = (0..24)
            .flat_map(|y| {
                if y % 2 == 0 {
                    [0xAA, 0x55]
                } else {
                    [0x55, 0xAA]
                }
            })
            .collect();
        // Raw 16x24 mask bytes for Flate/uncompressed and odd-width tests:
        let expected_default_packed: Vec<u8> = packed_jbig2.iter().map(|b| !b).collect();
        let expected_inverted_packed = packed_jbig2.clone();

        let build_mrc_pdf = |decode: [i64; 2], mask_data: Vec<u8>, mask_filter: Option<&str>| {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let mut mask_dict = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
                "Decode" => vec![decode[0].into(), decode[1].into()],
            };
            if let Some(f) = mask_filter {
                mask_dict.set("Filter", f);
            }
            let mask_id = doc.add_object(Stream::new(mask_dict, mask_data));
            let fg_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 16,
                    "Height" => 24,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                    "Filter" => "JPXDecode",
                    "SMask" => mask_id,
                },
                jp2_fg.clone(),
            ));
            let bg_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 16,
                    "Height" => 24,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                    "Filter" => "JPXDecode",
                },
                jp2_bg1.clone(),
            ));
            let content_id = doc.add_object(Stream::new(
                Dictionary::new(),
                b"q 16 0 0 24 0 0 cm /Bg Do /Fg Do Q".to_vec(),
            ));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 16.into(), 24.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Bg" => bg_id, "Fg" => fg_id },
                },
                "Contents" => content_id,
            });
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            bytes
        };

        let decode_gray8_png_to_packed = |png_bytes: &[u8], w: u32, h: u32| -> Vec<u8> {
            let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
            let mut reader = decoder.read_info().unwrap();
            let info = reader.info();
            assert_eq!((info.width, info.height), (w, h));
            assert_eq!(info.color_type, png::ColorType::Grayscale);
            assert_eq!(info.bit_depth, png::BitDepth::Eight);
            let mut pixels = vec![0u8; reader.output_buffer_size().unwrap()];
            let frame = reader.next_frame(&mut pixels).unwrap();
            let pixels = &pixels[..frame.buffer_size()];
            assert!(pixels.iter().all(|&p| p == 0 || p == 255));
            let stride = (w as usize).div_ceil(8);
            let mut packed = vec![0u8; stride * h as usize];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    if pixels[y * w as usize + x] == 255 {
                        packed[y * stride + x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
            packed
        };

        // Test default and inverted polarity on raw 1-bit mask.
        for (decode, expected_packed, expected_src_pol) in [
            ([0, 1], &expected_default_packed, "default"),
            ([1, 0], &expected_inverted_packed, "inverted"),
        ] {
            let pdf_bytes = build_mrc_pdf(decode, expected_default_packed.clone(), None);
            let mut mask_out = Vec::new();
            let mask_outcome = extract_mrc_decoded_source(
                pdf_bytes.as_slice(),
                pdf_bytes.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": "selectionMask",
                }))
                .unwrap(),
                &mut mask_out,
            )
            .unwrap();
            let ExtractMrcDecodedOutcome::Extracted(mask_receipt) = mask_outcome else {
                panic!("expected extracted mask, got {mask_outcome:?}");
            };
            assert_eq!(mask_receipt.selection_mask_decode, "default");
            assert_eq!(mask_receipt.source_decode_polarity, expected_src_pol);
            assert_eq!(mask_receipt.byte_length, mask_out.len() as u64);
            assert_eq!(
                decode_gray8_png_to_packed(&mask_out, 16, 24),
                *expected_packed
            );

            let mut fg_out = Vec::new();
            let fg_outcome = extract_mrc_decoded_source(
                pdf_bytes.as_slice(),
                pdf_bytes.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": "foreground",
                }))
                .unwrap(),
                &mut fg_out,
            )
            .unwrap();
            assert!(matches!(fg_outcome, ExtractMrcDecodedOutcome::Extracted(_)));
            assert_eq!(fg_out, jp2_fg);

            let mut bg_out = Vec::new();
            let bg_outcome = extract_mrc_decoded_source(
                pdf_bytes.as_slice(),
                pdf_bytes.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": "background",
                }))
                .unwrap(),
                &mut bg_out,
            )
            .unwrap();
            let ExtractMrcDecodedOutcome::Extracted(bg_receipt) = bg_outcome else {
                panic!("expected extracted background, got {bg_outcome:?}");
            };
            assert_eq!(bg_receipt.format, "png");
            assert_eq!(bg_receipt.byte_length, bg_out.len() as u64);
            assert!(bg_out.starts_with(b"\x89PNG\r\n\x1a\n"));

            // Memory budget refusal BEFORE allocation.
            let mut budget_out = Vec::new();
            let budget_outcome = extract_mrc_decoded_source(
                pdf_bytes.as_slice(),
                pdf_bytes.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": "background",
                    "maxMemoryBytes": 1024,
                }))
                .unwrap(),
                &mut budget_out,
            )
            .unwrap();
            assert_eq!(
                budget_outcome,
                ExtractMrcDecodedOutcome::Unsupported {
                    reason: "memory-budget-exceeded"
                }
            );
            assert!(budget_out.is_empty());
        }

        // Odd widths 1, 9, 17 px: non-zero padding bits in packed rows must be ignored!
        for odd_w in [1u32, 9, 17] {
            let h = 4u32;
            let stride = (odd_w as usize).div_ceil(8);
            let mut packed_with_dirty_padding = vec![0xFFu8; stride * h as usize];
            // Clear alternating pixel bits, leaving low padding bits set to 1.
            for y in 0..h as usize {
                for x in 0..odd_w as usize {
                    if (x + y) % 2 == 1 {
                        packed_with_dirty_padding[y * stride + x / 8] &= !(0x80 >> (x % 8));
                    }
                }
            }
            // Minimal valid raw J2K SOC+SIZ header for foreground odd_w x h (3 comps, 8 bpc).
            let mut j2k = vec![0xFF, 0x4F, 0xFF, 0x51, 0x00, 47];
            j2k.extend_from_slice(&[0x00, 0x00]); // Rsiz
            j2k.extend_from_slice(&odd_w.to_be_bytes()); // Xsiz
            j2k.extend_from_slice(&h.to_be_bytes()); // Ysiz
            j2k.extend_from_slice(&0u32.to_be_bytes()); // XOsiz
            j2k.extend_from_slice(&0u32.to_be_bytes()); // YOsiz
            j2k.extend_from_slice(&odd_w.to_be_bytes()); // XTsiz
            j2k.extend_from_slice(&h.to_be_bytes()); // YTsiz
            j2k.extend_from_slice(&0u32.to_be_bytes()); // XTOsiz
            j2k.extend_from_slice(&0u32.to_be_bytes()); // YTOsiz
            j2k.extend_from_slice(&3u16.to_be_bytes()); // Csiz
            for _ in 0..3 {
                j2k.extend_from_slice(&[7, 1, 1]);
            }
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let mask_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => i64::from(odd_w),
                    "Height" => i64::from(h),
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 1,
                },
                packed_with_dirty_padding,
            ));
            let fg_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => i64::from(odd_w),
                    "Height" => i64::from(h),
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                    "Filter" => "JPXDecode",
                    "SMask" => mask_id,
                },
                j2k.clone(),
            ));
            let bg_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => i64::from(odd_w),
                    "Height" => i64::from(h),
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                },
                vec![0x80u8; (odd_w * h * 3) as usize],
            ));
            let content_id = doc.add_object(Stream::new(
                Dictionary::new(),
                format!("q {odd_w} 0 0 {h} 0 0 cm /Bg Do /Fg Do Q").into_bytes(),
            ));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), i64::from(odd_w).into(), i64::from(h).into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Bg" => bg_id, "Fg" => fg_id } },
                "Contents" => content_id,
            });
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut pdf_bytes = Vec::new();
            doc.save_to(&mut pdf_bytes).unwrap();

            let mut mask_out = Vec::new();
            let outcome = extract_mrc_decoded_source(
                pdf_bytes.as_slice(),
                pdf_bytes.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": "selectionMask",
                }))
                .unwrap(),
                &mut mask_out,
            )
            .unwrap();
            assert!(matches!(outcome, ExtractMrcDecodedOutcome::Extracted(_)));
            let repacked = decode_gray8_png_to_packed(&mask_out, odd_w, h);
            let mut expected = vec![0u8; stride * h as usize];
            for y in 0..h as usize {
                for x in 0..odd_w as usize {
                    if (x + y) % 2 == 0 {
                        expected[y * stride + x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
            assert_eq!(repacked, expected, "odd width {odd_w} px mismatch");
        }

        // Real two-page shared-symbol JBIG2 fixture (both polarities) -> I2 and I3 return `jbig2-globals` with 0 bytes written.
        let sym_bytes = base64::engine::general_purpose::STANDARD
            .decode("AAAAAAABAAAAAC0AAAP//f8C/v7+AAAAAgAAAAI6T7hXbAP/WYSFELdxCgcnnSKUaAzFSTof/6w=")
            .unwrap();
        let p0_bytes = base64::engine::general_purpose::STANDARD
            .decode("AAAAATAAAQAAABMAAABAAAAAIAAAAAAAAAAAAAAAAAAAAgYiAAEAAAAfAAAAQAAAACAAAAAAAAAAAAAAAAAAAASeVodAyW//rA==")
            .unwrap();
        let p1_bytes = base64::engine::general_purpose::STANDARD
            .decode("AAAAAzAAAQAAABMAAABAAAAAIAAAAAAAAAAAAAAAAAAABAYiAAEAAAAfAAAAQAAAACAAAAAAAAAAAAAAAAAAAASeVpegC3//rA==")
            .unwrap();
        let mut gdoc = Document::with_version("1.7");
        let gpages = gdoc.new_object_id();
        let globals_id = gdoc.add_object(Stream::new(Dictionary::new(), sym_bytes));
        let mut page_refs = Vec::new();
        let mut page_meta = Vec::new();
        for (page_stream, decode, indirect_array_dp) in
            [(p0_bytes, [0i64, 1], false), (p1_bytes, [1i64, 0], true)]
        {
            let dp_dict = gdoc.add_object(dictionary! { "JBIG2Globals" => globals_id });
            let dp_obj = if indirect_array_dp {
                Object::Array(vec![Object::Reference(dp_dict)])
            } else {
                Object::Reference(dp_dict)
            };
            let mask_id = gdoc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 64,
                    "Height" => 32,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 1,
                    "Filter" => if indirect_array_dp {
                        Object::Array(vec![Object::Name(b"JBIG2Decode".to_vec())])
                    } else {
                        Object::Name(b"JBIG2Decode".to_vec())
                    },
                    "DecodeParms" => dp_obj,
                    "Decode" => vec![decode[0].into(), decode[1].into()],
                },
                page_stream.clone(),
            ));
            let fg_id = gdoc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 64,
                    "Height" => 32,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                    "Filter" => "JPXDecode",
                    "SMask" => mask_id,
                },
                jp2_fg.clone(),
            ));
            let bg_id = gdoc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 16,
                    "Height" => 8,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                },
                vec![0xffu8; 16 * 8 * 3],
            ));
            let content_id = gdoc.add_object(Stream::new(
                Dictionary::new(),
                b"q 64 0 0 32 0 0 cm /Bg Do /Fg Do Q".to_vec(),
            ));
            let pid = gdoc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => gpages,
                "MediaBox" => vec![0.into(), 0.into(), 64.into(), 32.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Bg" => bg_id, "Fg" => fg_id } },
                "Contents" => content_id,
            });
            page_refs.push(Object::Reference(pid));
            page_meta.push((mask_id, fg_id, page_stream.len() as u64));
        }
        gdoc.set_object(
            gpages,
            dictionary! { "Type" => "Pages", "Kids" => page_refs, "Count" => 2 },
        );
        let gcat = gdoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => gpages });
        gdoc.trailer.set("Root", gcat);
        let mut gbytes = Vec::new();
        gdoc.save_to(&mut gbytes).unwrap();
        for (idx, (mask_id, fg_id, mask_len)) in page_meta.into_iter().enumerate() {
            let page_num = (idx + 1) as u32;
            let mut out = Vec::new();
            let i2 = extract_mrc_layer_from_source(
                gbytes.as_slice(),
                gbytes.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": page_num,
                    "role": "selectionMask",
                    "objectNumber": mask_id.0,
                    "generationNumber": mask_id.1,
                    "expectedFilter": "JBIG2Decode",
                    "expectedWidthPx": 64,
                    "expectedHeightPx": 32,
                    "expectedBitsPerComponent": 1,
                    "expectedStreamLength": mask_len,
                    "parentObjectNumber": fg_id.0,
                    "parentGenerationNumber": fg_id.1,
                }))
                .unwrap(),
                &mut out,
            )
            .unwrap();
            assert_eq!(
                i2,
                ExtractMrcLayerOutcome::Unsupported {
                    reason: "jbig2-globals"
                }
            );
            assert!(out.is_empty());

            for layer in ["selectionMask", "foreground", "background"] {
                let i3 = extract_mrc_decoded_source(
                    gbytes.as_slice(),
                    gbytes.len() as u64,
                    &serde_json::to_vec(&serde_json::json!({
                        "pageNumber": page_num,
                        "layer": layer,
                    }))
                    .unwrap(),
                    &mut out,
                )
                .unwrap();
                assert_eq!(
                    i3,
                    ExtractMrcDecodedOutcome::Unsupported {
                        reason: "jbig2-globals"
                    }
                );
                assert!(out.is_empty());
            }
        }
    }

    #[test]
    fn op47_renders_file_backed_p6_and_reads_sparse_over_4gib_by_position() {
        // Construct a sparse PDF > 4 GiB with a 4x2 DeviceRGB image painted at 72 DPI.
        const PAD_START: u64 = 15;
        const PAD_LEN: u64 = 4_400_000_000;
        let pixels = vec![
            255, 0, 0, 0, 255, 0, 0, 0, 255, 128, 128, 128, 10, 20, 30, 40, 50, 60, 70, 80, 90,
            200, 210, 220,
        ];
        let mut tail = Vec::new();
        let mut offsets = Vec::new();
        let mut push_obj = |id: u32, body: &[u8]| {
            offsets.push((id, PAD_START + PAD_LEN + tail.len() as u64));
            tail.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            tail.extend_from_slice(body);
            tail.extend_from_slice(b"\nendobj\n");
        };
        push_obj(1, b"<< /Type /Catalog /Pages 2 0 R >>");
        push_obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        push_obj(
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 4 2] /Resources << /XObject << /Im 4 0 R >> >> /Contents 5 0 R >>",
        );
        let mut img_body = format!(
            "<< /Type /XObject /Subtype /Image /Width 4 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
            pixels.len()
        )
        .into_bytes();
        img_body.extend_from_slice(&pixels);
        img_body.extend_from_slice(b"\nendstream");
        push_obj(4, &img_body);
        let content = b"q 4 0 0 2 0 0 cm /Im Do Q";
        let mut content_body = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        content_body.extend_from_slice(content);
        content_body.extend_from_slice(b"\nendstream");
        push_obj(5, &content_body);

        let xref_offset = PAD_START + PAD_LEN + tail.len() as u64;
        tail.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for (_, off) in &offsets {
            tail.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        tail.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
                .as_bytes(),
        );

        struct VirtualSparseSource {
            head: [u8; 15],
            pad_start: u64,
            pad_len: u64,
            tail: Vec<u8>,
        }
        impl ByteSource for &VirtualSparseSource {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                let tail_start = self.pad_start + self.pad_len;
                let end = offset.checked_add(buffer.len() as u64).unwrap();
                if end <= self.pad_start {
                    buffer.copy_from_slice(
                        &self.head[offset as usize..(offset as usize + buffer.len())],
                    );
                    return Ok(());
                }
                if offset >= tail_start {
                    let rel = (offset - tail_start) as usize;
                    buffer.copy_from_slice(&self.tail[rel..rel + buffer.len()]);
                    return Ok(());
                }
                if end <= 65_536 {
                    for (idx, byte) in buffer.iter_mut().enumerate() {
                        let pos = offset + idx as u64;
                        *byte = if pos < self.pad_start {
                            self.head[pos as usize]
                        } else {
                            0
                        };
                    }
                    return Ok(());
                }
                if offset >= tail_start.saturating_sub(65_536) {
                    for (idx, byte) in buffer.iter_mut().enumerate() {
                        let pos = offset + idx as u64;
                        *byte = if pos >= tail_start {
                            self.tail[(pos - tail_start) as usize]
                        } else {
                            0
                        };
                    }
                    return Ok(());
                }
                panic!("Op 47 must not read unreferenced 4 GiB sparse padding (offset={offset}, len={})", buffer.len());
            }
            fn copy_range(
                &self,
                offset: u64,
                len: u64,
                output: &mut impl Write,
            ) -> std::io::Result<()> {
                let mut buf = vec![0u8; len as usize];
                self.read_at(offset, &mut buf)?;
                output.write_all(&buf)
            }
        }

        let sparse = VirtualSparseSource {
            head: *b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n",
            pad_start: PAD_START,
            pad_len: PAD_LEN,
            tail,
        };
        let total_len = PAD_START + PAD_LEN + sparse.tail.len() as u64;
        assert!(total_len > u64::from(u32::MAX));

        let mut ppm = Vec::new();
        let report = render_scan_cleanup_raster_source(
            &sparse,
            total_len,
            &serde_json::to_vec(&serde_json::json!({
                "pageNumber": 1,
                "dpi": 72.0,
                "renderBox": "cropBox",
                "includeAnnotations": false,
                "maxPixels": 64,
            }))
            .unwrap(),
            &mut ppm,
        )
        .unwrap();
        assert_eq!(
            report,
            RenderScanCleanupRasterFileReport::Rendered {
                format: "ppm",
                width: 4,
                height: 2,
                compatibility: SampleCompatibility::Exact,
                byte_length: ("P6\n4 2\n255\n".len() + pixels.len()) as u64,
            }
        );
        let mut compact_pdf = Vec::new();
        compact_pdf.extend_from_slice(&sparse.head);
        let mut compact_offsets = Vec::new();
        let mut push_compact = |id: u32, body: &[u8]| {
            compact_offsets.push(compact_pdf.len());
            compact_pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            compact_pdf.extend_from_slice(body);
            compact_pdf.extend_from_slice(b"\nendobj\n");
        };
        push_compact(1, b"<< /Type /Catalog /Pages 2 0 R >>");
        push_compact(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        push_compact(
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 4 2] /Resources << /XObject << /Im 4 0 R >> >> /Contents 5 0 R >>",
        );
        push_compact(4, &img_body);
        push_compact(5, &content_body);
        let compact_xref = compact_pdf.len();
        compact_pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for off in compact_offsets {
            compact_pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        compact_pdf.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{compact_xref}\n%%EOF\n")
                .as_bytes(),
        );
        let op24 = render_scan_cleanup_raster(
            &crate::load_browser_pdf(&compact_pdf).unwrap(),
            ScanRasterRequest {
                page_number: 1,
                dpi: 72.0,
                scale_to: None,
                render_box: ScanRasterBox::CropBox,
                include_annotations: false,
                native_samples_only: false,
                prefer_native_samples: false,
                slice: None,
                max_pixels: 64,
                max_source_image_pixels: None,
            },
        )
        .unwrap();
        let ScanRaster::Raster {
            width,
            height,
            rgb,
            compatibility,
        } = op24
        else {
            panic!("expected Op 24 raster, got {op24:?}");
        };
        assert_eq!(
            (width, height, compatibility),
            (4, 2, SampleCompatibility::Exact)
        );
        let mut expected_ppm = b"P6\n4 2\n255\n".to_vec();
        expected_ppm.extend_from_slice(&rgb);
        assert_eq!(ppm, expected_ppm);
    }

    #[test]
    fn max_source_image_pixels_admits_high_res_image_at_low_output_dpi() {
        // 72x72 pt page (72x72 = 5,184 px output at 72 DPI) containing a 200x200
        // (40,000 px) embedded grayscale scan.
        let (doc, _) = single_image_document(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 200,
                "Height" => 200,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![180; 200 * 200],
            b"q 72 0 0 72 0 0 cm /Scan Do Q",
            Dictionary::new(),
        );
        let base_request = ScanRasterRequest {
            page_number: 1,
            dpi: 72.0,
            scale_to: None,
            render_box: ScanRasterBox::CropBox,
            include_annotations: false,
            native_samples_only: false,
            prefer_native_samples: false,
            slice: Some(ScanRasterSlice {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
            }),
            max_pixels: 16,
            max_source_image_pixels: None,
        };
        // Without `max_source_image_pixels`, the 40,000-px source exceeds `max_pixels = 16`.
        assert!(render_scan_cleanup_raster(&doc, base_request).is_err());

        // Tighter than 40,000 still rejects.
        assert!(render_scan_cleanup_raster(
            &doc,
            ScanRasterRequest {
                max_source_image_pixels: Some(39_999),
                ..base_request
            },
        )
        .is_err());

        // Admitting the 40,000-px source while capping output to 16 px renders cleanly.
        let rendered = render_scan_cleanup_raster(
            &doc,
            ScanRasterRequest {
                max_source_image_pixels: Some(40_000),
                ..base_request
            },
        )
        .unwrap();
        assert!(matches!(
            rendered,
            ScanRaster::Raster {
                width: 4,
                height: 4,
                compatibility: SampleCompatibility::Exact,
                ..
            }
        ));

        // Output budget `max_pixels` is still strictly enforced even when
        // `max_source_image_pixels` is large.
        assert!(render_scan_cleanup_raster(
            &doc,
            ScanRasterRequest {
                slice: Some(ScanRasterSlice {
                    x: 0,
                    y: 0,
                    width: 5,
                    height: 5,
                }),
                max_pixels: 16,
                max_source_image_pixels: Some(100_000),
                ..base_request
            },
        )
        .is_err());
    }

    #[test]
    fn s4_extgstate_group_form_resolves_indirect_filter_and_marks_broken_filter_incomplete() {
        let mut form_content = b"q 96 0 0 80 0 0 cm /Im Do Q\n".to_vec();
        // Pad with whitespace so `lopdf::Stream::compress()` always engages FlateDecode.
        form_content.extend_from_slice(&[b' '; 128]);
        let mut tmp_stream = Stream::new(Dictionary::new(), form_content);
        tmp_stream.compress().unwrap();
        assert_eq!(
            tmp_stream
                .dict
                .get(b"Filter")
                .ok()
                .and_then(|obj| obj.as_name().ok()),
            Some(b"FlateDecode".as_slice())
        );
        let compressed_group = tmp_stream.content;

        let build_pdf = |filter_obj_bytes: &[u8], stream_bytes: &[u8], use_array_ref: bool| {
            let mut pdf = Vec::new();
            pdf.extend_from_slice(b"%PDF-1.7\n");
            let mut offsets = Vec::new();
            let mut push = |id: u32, body: &[u8]| {
                offsets.push((id, pdf.len()));
                pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
                pdf.extend_from_slice(body);
                pdf.extend_from_slice(b"\nendobj\n");
            };
            push(1, b"<< /Type /Catalog /Pages 2 0 R >>");
            push(
                2,
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 96 80] >>",
            );
            push(
                3,
                b"<< /Type /Page /Parent 2 0 R /Resources << /ExtGState << /S 5 0 R >> >> /Contents 4 0 R >>",
            );
            let page_cmd = b"q /S gs 0 0 96 80 re f Q";
            let mut page_stream =
                format!("<< /Length {} >>\nstream\n", page_cmd.len()).into_bytes();
            page_stream.extend_from_slice(page_cmd);
            page_stream.extend_from_slice(b"\nendstream");
            push(4, &page_stream);
            push(
                5,
                b"<< /Type /ExtGState /SMask << /S /Luminosity /G 6 0 R >> >>",
            );
            let filter_field = if use_array_ref {
                "/Filter 12 0 R"
            } else {
                "/Filter 11 0 R"
            };
            let mut group_stream = format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 96 80] /Group << /S /Transparency /CS /DeviceGray >> /Resources << /XObject << /Im 7 0 R >> >> {filter_field} /Length {} >>\nstream\n",
                stream_bytes.len()
            )
            .into_bytes();
            group_stream.extend_from_slice(stream_bytes);
            group_stream.extend_from_slice(b"\nendstream");
            push(6, &group_stream);
            let img_data = [0u8, 255, 0, 255, 0, 255];
            let mut img_stream = format!(
                "<< /Type /XObject /Subtype /Image /Width 3 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n",
                img_data.len()
            )
            .into_bytes();
            img_stream.extend_from_slice(&img_data);
            img_stream.extend_from_slice(b"\nendstream");
            push(7, &img_stream);
            push(8, b"null");
            push(9, b"null");
            push(10, b"null");
            push(11, filter_obj_bytes);
            if use_array_ref {
                push(12, b"[11 0 R]");
            }
            let xref_pos = pdf.len();
            let count = offsets.len() + 1;
            pdf.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
            for (_, off) in &offsets {
                pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
            pdf.extend_from_slice(
                format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n")
                    .as_bytes(),
            );
            pdf
        };

        // Direct indirect `/Filter 11 0 R` -> `/FlateDecode` must inventory object 7 cleanly.
        let pdf_direct = build_pdf(b"/FlateDecode", &compressed_group, false);
        let json_direct: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(pdf_direct.as_slice(), pdf_direct.len() as u64, &[1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(json_direct["pages"][0]["rasterInventoryComplete"], true);
        let uses = json_direct["pages"][0]["rasterUses"].as_array().unwrap();
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0]["actualObjectNumber"], 7);
        assert_eq!(uses[0]["inSoftMaskGroup"], true);

        // Indirect filter array `/Filter 12 0 R` -> `[11 0 R]` -> `/FlateDecode` also works.
        let pdf_array = build_pdf(b"/FlateDecode", &compressed_group, true);
        let json_array: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(pdf_array.as_slice(), pdf_array.len() as u64, &[1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(json_array["pages"][0]["rasterInventoryComplete"], true);
        assert_eq!(
            json_array["pages"][0]["rasterUses"][0]["actualObjectNumber"],
            7
        );

        // Unknown / broken indirect filter must mark the inventory incomplete (never silent 0 rows).
        let pdf_bad = build_pdf(b"/UnknownBogusFilter", &compressed_group, false);
        let json_bad: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(pdf_bad.as_slice(), pdf_bad.len() as u64, &[1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(json_bad["pages"][0]["rasterInventoryComplete"], false);
        assert!(json_bad["pages"][0]["rasterUses"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn s5_hidden_gs_activation_is_not_realized_by_hidden_do_xobject() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let ocg_layer = doc.add_object(dictionary! { "Type" => "OCG", "Name" => "LayerOff" });
        let ocg_img = doc.add_object(dictionary! { "Type" => "OCG", "Name" => "ImageOff" });
        let group_img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 3,
                "Height" => 2,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0, 255, 0, 255, 0, 255],
        ));
        let group_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 96.into(), 80.into()],
                "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceGray" },
                "Resources" => dictionary! { "XObject" => dictionary! { "Im" => group_img_id } },
            },
            b"q 96 0 0 80 0 0 cm /Im Do Q".to_vec(),
        ));
        let gs_id = doc.add_object(dictionary! {
            "Type" => "ExtGState",
            "SMask" => dictionary! { "S" => "Luminosity", "G" => group_form_id },
        });
        let hidden_img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 4,
                "Height" => 4,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
                "OC" => ocg_img,
            },
            vec![128; 16],
        ));
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"/OC /L BDC /S gs EMC /Hidden Do".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 96.into(), 80.into()],
            "Resources" => dictionary! {
                "Properties" => dictionary! { "L" => ocg_layer },
                "ExtGState" => dictionary! { "S" => gs_id },
                "XObject" => dictionary! { "Hidden" => hidden_img_id },
            },
            "Contents" => content_id,
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "OCProperties" => dictionary! {
                "OCGs" => vec![ocg_layer.into(), ocg_img.into()],
                "D" => dictionary! {
                    "BaseState" => "ON",
                    "OFF" => vec![ocg_layer.into(), ocg_img.into()],
                },
            },
        });
        doc.trailer.set("Root", catalog_id);

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let json: serde_json::Value = serde_json::from_slice(
            &inspect_scan_cleanup_pdf_source(bytes.as_slice(), bytes.len() as u64, &[1]).unwrap(),
        )
        .unwrap();
        assert_eq!(json["pages"][0]["rasterInventoryComplete"], true);
        assert_eq!(json["pages"][0]["rasterUses"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn s6_i3_refuses_conflicting_placements_of_same_foreground_and_mask() {
        use base64::Engine;
        let jp2_bg = base64::engine::general_purpose::STANDARD
            .decode("AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAFGanAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAADDAAH/k8P1AwlxPMfwBAjYz+wGBEUewfeBAALwwPvAgAiGwPvAgAnXwPgCgHxgQAJlB8BwMAfGBAgEwPsA4A+MCAGZogPAfMEgPmDADy9kSwy2FrhTVsA+AOAfGFAQMRUOOo+xNsD6QsB8wUAPM/cQlA4+nUXFwHwiwHwigCIcCByRLAMYHkTAOCgHBiFvLVsXwHwiwHwiACIcaOEtLVzhHcARwBEANUkdZq2gCEB7wBHAEYA2oRlnann/2Q==")
            .unwrap();
        let jp2_fg = base64::engine::general_purpose::STANDARD
            .decode("AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAE/anAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAC8AAH/k8D5gQAG0sfeBAMqx9gECCfB8AICwIQIwPvAgAncwPsA4A+MCAJtpwnAfSDgD4AQCP3cBMD4AoA+MCABnwPAfMEgPmDADy9kSwy2FmwnocA+AOAfGFAQMQwOOo+xNsD4wUB8wQAPLw499ufAfAHAfCKAIhwJLAMYHkTAOCgHBiFvLVsXwHwiwHwBgCIcaOEtLVziwBLAEQA2nZXUG2atoAiAZ23AEcARgDahGWdqef/Z")
            .unwrap();
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mask_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
            },
            vec![0xAAu8; 48],
        ));
        let fg_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
                "SMask" => mask_id,
            },
            jp2_fg,
        ));
        let bg_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
            },
            jp2_bg,
        ));
        // Same foreground object painted full-page AND again at half size with an offset.
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 16 0 0 24 0 0 cm /Bg Do /Fg Do Q q 8 0 0 12 4 6 cm /Fg Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 16.into(), 24.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Bg" => bg_id, "Fg" => fg_id } },
            "Contents" => content_id,
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut pdf_bytes = Vec::new();
        doc.save_to(&mut pdf_bytes).unwrap();

        for layer in ["selectionMask", "foreground", "background"] {
            let mut out = Vec::new();
            let outcome = extract_mrc_decoded_source(
                pdf_bytes.as_slice(),
                pdf_bytes.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": layer,
                }))
                .unwrap(),
                &mut out,
            )
            .unwrap();
            assert_eq!(
                outcome,
                ExtractMrcDecodedOutcome::Unsupported {
                    reason: "ambiguous-mrc-rows"
                },
                "layer={layer}"
            );
            assert!(out.is_empty(), "layer={layer} must write 0 bytes");
        }
    }

    #[test]
    fn s7_i3_checks_form_resource_scope_default_rgb_override() {
        use base64::Engine;
        let jp2_bg = base64::engine::general_purpose::STANDARD
            .decode("AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAFGanAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAADDAAH/k8P1AwlxPMfwBAjYz+wGBEUewfeBAALwwPvAgAiGwPvAgAnXwPgCgHxgQAJlB8BwMAfGBAgEwPsA4A+MCAGZogPAfMEgPmDADy9kSwy2FrhTVsA+AOAfGFAQMRUOOo+xNsD6QsB8wUAPM/cQlA4+nUXFwHwiwHwigCIcCByRLAMYHkTAOCgHBiFvLVsXwHwiwHwiACIcaOEtLVzhHcARwBEANUkdZq2gCEB7wBHAEYA2oRlnann/2Q==")
            .unwrap();
        let jp2_fg = base64::engine::general_purpose::STANDARD
            .decode("AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAE/anAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAC8AAH/k8D5gQAG0sfeBAMqx9gECCfB8AICwIQIwPvAgAncwPsA4A+MCAJtpwnAfSDgD4AQCP3cBMD4AoA+MCABnwPAfMEgPmDADy9kSwy2FmwnocA+AOAfGFAQMQwOOo+xNsD4wUB8wQAPLw499ufAfAHAfCKAIhwJLAMYHkTAOCgHBiFvLVsXwHwiwHwBgCIcaOEtLVziwBLAEQA2nZXUG2atoAiAZ23AEcARgDahGWdqef/Z")
            .unwrap();
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mask_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
            },
            vec![0xAAu8; 48],
        ));
        let fg_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
                "SMask" => mask_id,
            },
            jp2_fg,
        ));
        let bg_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
            },
            jp2_bg,
        ));
        let cal_rgb = Object::Array(vec![
            Object::Name(b"CalRGB".to_vec()),
            Object::Dictionary(dictionary! {
                "WhitePoint" => vec![0.9505f32.into(), 1.0f32.into(), 1.089f32.into()],
            }),
        ]);
        // 3-plane MRC painted inside a Form XObject that overrides /DefaultRGB with CalRGB,
        // while the page's own /Resources has no /ColorSpace entry.
        let form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 16.into(), 24.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Bg" => bg_id, "Fg" => fg_id },
                    "ColorSpace" => dictionary! { "DefaultRGB" => cal_rgb },
                },
            },
            b"q 16 0 0 24 0 0 cm /Bg Do /Fg Do Q".to_vec(),
        ));
        let content_id = doc.add_object(Stream::new(Dictionary::new(), b"/F Do".to_vec()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 16.into(), 24.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "F" => form_id } },
            "Contents" => content_id,
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut pdf_bytes = Vec::new();
        doc.save_to(&mut pdf_bytes).unwrap();

        for layer in ["selectionMask", "foreground", "background"] {
            let mut out = Vec::new();
            let outcome = extract_mrc_decoded_source(
                pdf_bytes.as_slice(),
                pdf_bytes.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": layer,
                }))
                .unwrap(),
                &mut out,
            )
            .unwrap();
            assert_eq!(
                outcome,
                ExtractMrcDecodedOutcome::Unsupported {
                    reason: "unsupported-color-space"
                },
                "layer={layer}"
            );
            assert!(out.is_empty(), "layer={layer} must write 0 bytes");
        }
    }

    #[test]
    fn s8_i3_refuses_transport_wrapped_jpx_background_for_entire_cohort() {
        use base64::Engine;

        let jp2_bg = base64::engine::general_purpose::STANDARD
            .decode("AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAFGanAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAADDAAH/k8P1AwlxPMfwBAjYz+wGBEUewfeBAALwwPvAgAiGwPvAgAnXwPgCgHxgQAJlB8BwMAfGBAgEwPsA4A+MCAGZogPAfMEgPmDADy9kSwy2FrhTVsA+AOAfGFAQMRUOOo+xNsD6QsB8wUAPM/cQlA4+nUXFwHwiwHwigCIcCByRLAMYHkTAOCgHBiFvLVsXwHwiwHwiACIcaOEtLVzhHcARwBEANUkdZq2gCEB7wBHAEYA2oRlnann/2Q==")
            .unwrap();
        let jp2_fg = base64::engine::general_purpose::STANDARD
            .decode("AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAE/anAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAC8AAH/k8D5gQAG0sfeBAMqx9gECCfB8AICwIQIwPvAgAncwPsA4A+MCAJtpwnAfSDgD4AQCP3cBMD4AoA+MCABnwPAfMEgPmDADy9kSwy2FmwnocA+AOAfGFAQMQwOOo+xNsD4wUB8wQAPLw499ufAfAHAfCKAIhwJLAMYHkTAOCgHBiFvLVsXwHwiwHwBgCIcaOEtLVziwBLAEQA2nZXUG2atoAiAZ23AEcARgDahGWdqef/Z")
            .unwrap();
        let mut flate_bg = Stream::new(Dictionary::new(), jp2_bg);
        flate_bg.compress().unwrap();
        let wrapped_bg = flate_bg.content;

        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mask_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
            },
            vec![0xAAu8; 48],
        ));
        let fg_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
                "SMask" => mask_id,
            },
            jp2_fg,
        ));
        let bg_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 24,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => vec![Object::Name(b"FlateDecode".to_vec()), Object::Name(b"JPXDecode".to_vec())],
            },
            wrapped_bg,
        ));
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 16 0 0 24 0 0 cm /Bg Do /Fg Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 16.into(), 24.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Bg" => bg_id, "Fg" => fg_id } },
            "Contents" => content_id,
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut pdf_bytes = Vec::new();
        doc.save_to(&mut pdf_bytes).unwrap();

        for layer in ["selectionMask", "foreground", "background"] {
            let mut out = Vec::new();
            let outcome = extract_mrc_decoded_source(
                pdf_bytes.as_slice(),
                pdf_bytes.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": layer,
                }))
                .unwrap(),
                &mut out,
            )
            .unwrap();
            assert_eq!(
                outcome,
                ExtractMrcDecodedOutcome::Unsupported {
                    reason: "transport-wrapped-jpx"
                },
                "layer={layer}"
            );
            assert!(out.is_empty(), "layer={layer} must write 0 bytes");
        }
    }

    #[test]
    fn s10_i3_ignores_unused_default_gray_in_form_for_device_rgb_background() {
        use base64::Engine;

        let jp2_bg = base64::engine::general_purpose::STANDARD
            .decode("AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAFGanAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAADDAAH/k8P1AwlxPMfwBAjYz+wGBEUewfeBAALwwPvAgAiGwPvAgAnXwPgCgHxgQAJlB8BwMAfGBAgEwPsA4A+MCAGZogPAfMEgPmDADy9kSwy2FrhTVsA+AOAfGFAQMRUOOo+xNsD6QsB8wUAPM/cQlA4+nUXFwHwiwHwigCIcCByRLAMYHkTAOCgHBiFvLVsXwHwiwHwiACIcaOEtLVzhHcARwBEANUkdZq2gCEB7wBHAEYA2oRlnann/2Q==")
            .unwrap();
        let jp2_fg = base64::engine::general_purpose::STANDARD
            .decode("AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAE/anAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAC8AAH/k8D5gQAG0sfeBAMqx9gECCfB8AICwIQIwPvAgAncwPsA4A+MCAJtpwnAfSDgD4AQCP3cBMD4AoA+MCABnwPAfMEgPmDADy9kSwy2FmwnocA+AOAfGFAQMQwOOo+xNsD4wUB8wQAPLw499ufAfAHAfCKAIhwJLAMYHkTAOCgHBiFvLVsXwHwiwHwBgCIcaOEtLVziwBLAEQA2nZXUG2atoAiAZ23AEcARgDahGWdqef/Z")
            .unwrap();

        let build_pdf = |form_default_key: &str, cs_name: &[u8]| -> Vec<u8> {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let mask_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 16,
                    "Height" => 24,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 1,
                },
                vec![0xAAu8; 48],
            ));
            let fg_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 16,
                    "Height" => 24,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                    "Filter" => "JPXDecode",
                    "SMask" => mask_id,
                },
                jp2_fg.clone(),
            ));
            let bg_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 16,
                    "Height" => 24,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                    "Filter" => "JPXDecode",
                },
                jp2_bg.clone(),
            ));
            let cal_cs = Object::Array(vec![
                Object::Name(cs_name.to_vec()),
                Object::Dictionary(dictionary! {
                    "WhitePoint" => vec![0.9505f32.into(), 1.0f32.into(), 1.089f32.into()],
                }),
            ]);
            let mut cs_dict = Dictionary::new();
            cs_dict.set(form_default_key, cal_cs);
            let form_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 16.into(), 24.into()],
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "Bg" => bg_id },
                        "ColorSpace" => cs_dict,
                    },
                },
                b"q 16 0 0 24 0 0 cm /Bg Do Q".to_vec(),
            ));
            let content_id = doc.add_object(Stream::new(
                Dictionary::new(),
                b"q 16 0 0 24 0 0 cm /Bg Do Q /F Do q 16 0 0 24 0 0 cm /Fg Do Q".to_vec(),
            ));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 16.into(), 24.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Bg" => bg_id, "Fg" => fg_id, "F" => form_id }
                },
                "Contents" => content_id,
            });
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", cat);
            let mut pdf_bytes = Vec::new();
            doc.save_to(&mut pdf_bytes).unwrap();
            pdf_bytes
        };

        // 1. Form with unused /DefaultGray does NOT affect DeviceRGB background -> extracted.
        let pdf_default_gray = build_pdf("DefaultGray", b"CalGray");
        for layer in ["selectionMask", "foreground", "background"] {
            let mut out = Vec::new();
            let outcome = extract_mrc_decoded_source(
                pdf_default_gray.as_slice(),
                pdf_default_gray.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": layer,
                }))
                .unwrap(),
                &mut out,
            )
            .unwrap();
            assert!(
                matches!(outcome, ExtractMrcDecodedOutcome::Extracted { .. }),
                "expected extracted for layer={layer}, got {outcome:?}"
            );
            assert!(!out.is_empty(), "layer={layer} must write bytes");
        }

        // 2. Form with /DefaultRGB DOES remap the DeviceRGB background -> unsupported.
        let pdf_default_rgb = build_pdf("DefaultRGB", b"CalRGB");
        for layer in ["selectionMask", "foreground", "background"] {
            let mut out = Vec::new();
            let outcome = extract_mrc_decoded_source(
                pdf_default_rgb.as_slice(),
                pdf_default_rgb.len() as u64,
                &serde_json::to_vec(&serde_json::json!({
                    "pageNumber": 1,
                    "layer": layer,
                }))
                .unwrap(),
                &mut out,
            )
            .unwrap();
            assert!(
                matches!(outcome, ExtractMrcDecodedOutcome::Unsupported { .. }),
                "expected unsupported for layer={layer}, got {outcome:?}"
            );
            assert!(out.is_empty(), "layer={layer} must write 0 bytes");
        }
    }
}

#[derive(Clone, Copy)]
enum ScanInput<'a> {
    Bytes(&'a [u8]),
    Snapshot(&'a dyn evb_native_support::job::Host),
}
impl ByteSource for ScanInput<'_> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
        match self {
            Self::Bytes(bytes) => ByteSource::read_at(bytes, offset, buffer),
            Self::Snapshot(host) => host.read_at(0, offset, buffer),
        }
    }
    fn copy_range(
        &self,
        mut offset: u64,
        mut len: u64,
        output: &mut impl Write,
    ) -> std::io::Result<()> {
        let mut chunk = vec![0; len.min(1 << 20) as usize];
        while len > 0 {
            let size = len.min(chunk.len() as u64) as usize;
            self.read_at(offset, &mut chunk[..size])?;
            output.write_all(&chunk[..size])?;
            offset += size as u64;
            len -= size as u64;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct ScratchSource<'a> {
    host: &'a dyn evb_native_support::job::Host,
    name: &'a str,
}
impl ByteSource for ScratchSource<'_> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
        self.host.read_scratch_at(self.name, offset, buffer)
    }
    fn copy_range(
        &self,
        mut offset: u64,
        mut len: u64,
        output: &mut impl Write,
    ) -> std::io::Result<()> {
        let mut chunk = vec![0; len.min(1 << 20) as usize];
        while len > 0 {
            let size = len.min(chunk.len() as u64) as usize;
            self.read_at(offset, &mut chunk[..size])?;
            output.write_all(&chunk[..size])?;
            offset += size as u64;
            len -= size as u64;
        }
        Ok(())
    }
}

/// A scan job owns one range-backed index across inspection, analysis and export.
pub struct ScanSource<'a> {
    data: ScanInput<'a>,
    len: u64,
    session: ScanCleanupSourceSession<ScanInput<'a>>,
    /// Kept between slices, so that a page does not read the whole index again.
    slices: Option<evb_pdf_reader::pdf_source::ViewerSourceSession<ScanInput<'a>>>,
}
impl<'a> ScanSource<'a> {
    pub fn open(data: &'a [u8]) -> Result<Self> {
        Self::new(ScanInput::Bytes(data), data.len() as u64)
    }
    pub fn snapshot(host: &'a impl evb_native_support::job::Host) -> Result<Self> {
        Self::new(ScanInput::Snapshot(host), host.input_len(0)?)
    }
    fn new(data: ScanInput<'a>, len: u64) -> Result<Self> {
        Ok(Self {
            data,
            len,
            session: ScanCleanupSourceSession::open(data, len)?,
            slices: None,
        })
    }
    pub fn page_count(&self) -> u32 {
        self.session.page_count()
    }
    pub fn inspect(&mut self, first: u32, last: u32) -> Result<Vec<u8>> {
        inspect_scan_cleanup_pdf_range_session(&mut self.session, first, last)
    }
    /// Every page as `inspect` describes its boxes and rotation, from the page tree
    /// that is already open. What a page paints takes `inspect`, which parses its content.
    pub fn outline(&self) -> Result<Vec<serde_json::Value>> {
        let source = self.session.source();
        let resolver = crate::PageTreeResolver::new(&source.document)?;
        (1..=self.page_count())
            .map(|number| {
                let (page_id, ancestors) =
                    resolver.page_id_with_ancestors(&source.document, number)?;
                let ancestors = ancestors.as_deref();
                Ok(serde_json::to_value(page_size_entry(
                    source,
                    number,
                    page_id,
                    resolve_page_rotation_with_ancestors(source, page_id, ancestors)?,
                    crate::resolve_poppler_page_rotation(source, page_id, ancestors),
                    resolve_page_view(source, page_id)?,
                    None,
                )?)?)
            })
            .collect()
    }
    /// Whether `raster` can answer at all: a catalog output intent rules out every page.
    /// A page cut out of the file no longer carries the intent, so ask the file.
    pub fn allows_native_samples(&self) -> bool {
        !catalog_has_non_device_output_intent(&self.session.source().document)
    }
    pub fn slice(&mut self, page: u32, max: usize) -> Result<Vec<u8>> {
        use evb_pdf_reader::pdf_source::{
            viewer::{appearances::ReaderSliceOptions, slice::read_selected_page_slice},
            ViewerSourceSession,
        };
        let session = match &mut self.slices {
            Some(session) => session,
            slot => slot.insert(ViewerSourceSession::persistent(self.data, self.len)?),
        };
        let slice = read_selected_page_slice(
            &session.source,
            session.len,
            &mut session.indexes,
            page,
            max,
            0,
            &ReaderSliceOptions::default(),
        );
        session.finish_request();
        slice
    }
    pub fn slice_view(&mut self, page: u32, media: bool, max: usize) -> Result<Vec<u8>> {
        let mut bytes = self.slice(page, max)?;
        if media {
            let mut revision = Vec::new();
            crate::page_geometry::remove_crop_from_pages_to_source(
                bytes.as_slice(),
                bytes.len() as u64,
                &[1],
                |appended| {
                    revision.extend_from_slice(appended);
                    Ok(revision.clone())
                },
            )?;
            bytes.extend_from_slice(&revision);
            if bytes.len() > max {
                return Err("Uncropped page slice exceeds admission limit".into());
            }
        }
        Ok(bytes)
    }
    pub fn raster(
        &mut self,
        page: u32,
        dpi: f64,
        media: bool,
        max_pixels: u64,
    ) -> Result<Option<Vec<u8>>> {
        let request = serde_json::json!({"pageNumber":page,"dpi":dpi,"renderBox":if media{"mediaBox"}else{"cropBox"},"preferNativeSamples":true,"maxPixels":max_pixels,"maxSourceImagePixels":160000000});
        let mut bytes = Vec::new();
        Ok(
            match render_scan_cleanup_raster_session(
                &mut self.session,
                &serde_json::to_vec(&request)?,
                &mut bytes,
            )? {
                RenderScanCleanupRasterFileReport::Rendered { .. } => Some(bytes),
                RenderScanCleanupRasterFileReport::Unsupported { .. } => None,
            },
        )
    }
    pub fn layer(
        &mut self,
        page: u32,
        mask: bool,
        size: (f64, f64),
    ) -> Result<Option<(Vec<u8>, usize)>> {
        let request = serde_json::json!({
            "pageNumber": page,
            "layer": if mask { "selectionMask" } else { "background" },
            "backgroundFormat": "ppm",
            "selectionMaskFormat": "pbm",
        });
        let mut bytes = Vec::new();
        Ok(
            match extract_mrc_decoded_session(
                &mut self.session,
                &serde_json::to_vec(&request)?,
                &mut bytes,
            )? {
                ExtractMrcDecodedOutcome::Extracted(r) => {
                    let points = |px: u32| f64::from(px) * 72. / r.foreground_physical_dpi;
                    ((points(r.foreground_width_px) - size.0).abs() <= 0.001
                        && (points(r.foreground_height_px) - size.1).abs() <= 0.001)
                        .then_some((bytes, r.background_width_px as usize))
                }
                ExtractMrcDecodedOutcome::Unsupported { .. } => None,
                ExtractMrcDecodedOutcome::Failed { message, .. } => return Err(message.into()),
            },
        )
    }
    pub fn split(&self, plan: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut full = vec![];
        let mut append = vec![];
        let mut instructions = crate::split_pages::parse_split_pages(plan)?;
        instructions.from_scan_inspection = true;
        let (_, report) = crate::split_pages::split_pages_to_sink(
            self.data,
            self.len,
            &instructions,
            &mut full,
            |revision| {
                self.data.copy_range(0, self.len, &mut append)?;
                append.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )?;
        Ok((if append.is_empty() { full } else { append }, report))
    }
    pub fn overlay(&self, output: &[u8], plan: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut full = vec![];
        let mut append = vec![];
        let target = ScanInput::Bytes(output);
        let (_, report) = crate::overlay_sources::overlay_text_to_sink(
            || target,
            output.len() as u64,
            || self.data,
            self.len,
            || target,
            plan,
            &mut full,
            |at, revision| {
                if append.is_empty() {
                    append.extend_from_slice(output);
                }
                if append.len() as u64 != at {
                    return Err("Scan overlay append offset mismatch".into());
                }
                append.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )?;
        Ok((if append.is_empty() { full } else { append }, report))
    }
    pub fn visibility(&self, pages: &[u32]) -> Result<Vec<u8>> {
        crate::visibility::ocr_text_visibility_from_source(self.data, self.len, pages, false)
    }
    pub fn join(parts: &[Vec<u8>]) -> Result<Vec<u8>> {
        let sources = crate::open_page_structure_sources(
            parts.iter().map(|b| Ok((b.as_slice(), b.len() as u64))),
        )?;
        crate::edit_page_structure(crate::PageStructureEdit::Merge, &sources)?
            .write(&sources, Vec::new())
    }
    /// Counts pages of a scratch PDF without reading its streams into RAM.
    pub fn scratch_page_count(host: &dyn evb_native_support::job::Host, name: &str) -> Result<u32> {
        let len = host.scratch_len(name)?.ok_or_else(|| {
            domain_error(NativeErrorCode::Io, format!("Missing scratch file {name}"))
        })?;
        let pdf = crate::SourcePdf::open_plaintext(ScratchSource { host, name }, len)?;
        Ok(crate::page_tree_ops::page_count(&pdf.document))
    }
    /// Streams `split-pages` directly into scratch file `output_name`.
    pub fn split_to_scratch(
        &self,
        host: &dyn evb_native_support::job::Host,
        plan: &[u8],
        output_name: &str,
    ) -> Result<Vec<u8>> {
        let full_name = format!("{output_name}.split-full");
        let append_name = format!("{output_name}.split-append");
        let mut used_append = false;
        let mut instructions = crate::split_pages::parse_split_pages(plan)?;
        instructions.from_scan_inspection = true;
        let result = (|| -> Result<Vec<u8>> {
            let mut full_sink =
                std::io::BufWriter::with_capacity(1 << 20, host.create(&full_name)?);
            let (_, report) = crate::split_pages::split_pages_to_sink(
                self.data,
                self.len,
                &instructions,
                &mut full_sink,
                |revision| {
                    let mut append_sink =
                        std::io::BufWriter::with_capacity(1 << 20, host.create(&append_name)?);
                    self.data.copy_range(0, self.len, &mut append_sink)?;
                    append_sink.write_all(revision)?;
                    append_sink.flush()?;
                    used_append = true;
                    Ok(revision.to_vec())
                },
            )?;
            full_sink.flush()?;
            Ok(report)
        })();
        match result {
            Ok(report) => {
                if used_append {
                    let _ = host.remove(&full_name);
                    host.rename(&append_name, output_name)?;
                } else {
                    let _ = host.remove(&append_name);
                    host.rename(&full_name, output_name)?;
                }
                Ok(report)
            }
            Err(error) => {
                let _ = host.remove(&full_name);
                let _ = host.remove(&append_name);
                Err(error)
            }
        }
    }
    /// Streams `merge_sources` across scratch files directly into `output_name`.
    pub fn join_scratch(
        host: &dyn evb_native_support::job::Host,
        names: &[String],
        output_name: &str,
    ) -> Result<u32> {
        let mut inputs = Vec::with_capacity(names.len());
        for name in names {
            let len = host.scratch_len(name)?.ok_or_else(|| {
                domain_error(NativeErrorCode::Io, format!("Missing scratch file {name}"))
            })?;
            inputs.push((ScratchSource { host, name }, len));
        }
        let result = (|| -> Result<u32> {
            let mut output = host.create(output_name)?;
            let merged = crate::merge_sources(&inputs, &mut output)?;
            output.flush()?;
            Ok(merged.page_count)
        })();
        if result.is_err() {
            let _ = host.remove(output_name);
        }
        result
    }
    /// Streams `overlay-text` from scratch `target_name` into `output_name`
    /// without loading whole-book image streams into RAM.
    pub fn overlay_scratch(
        &self,
        host: &dyn evb_native_support::job::Host,
        target_name: &str,
        plan: &[u8],
        output_name: &str,
    ) -> Result<Vec<u8>> {
        let target_len = host.scratch_len(target_name)?.ok_or_else(|| {
            domain_error(
                NativeErrorCode::Io,
                format!("Missing scratch file {target_name}"),
            )
        })?;
        let target = ScratchSource {
            host,
            name: target_name,
        };
        let base_name = format!("{output_name}.overlay-base");
        let streamed = crate::overlay_sources::overlay_text_streaming(
            || target,
            target_len,
            || self.data,
            self.len,
            plan,
            || {
                let writer = host.create(&base_name)?;
                Ok(std::io::BufWriter::with_capacity(1 << 20, writer))
            },
            || {
                let len = host.scratch_len(&base_name)?.ok_or_else(|| {
                    domain_error(NativeErrorCode::Io, "Missing overlay base scratch file")
                })?;
                Ok((
                    ScratchSource {
                        host,
                        name: &base_name,
                    },
                    len,
                ))
            },
            |revision| match revision {
                None => {
                    host.rename(&base_name, output_name)?;
                    Ok(())
                }
                Some(revision) => {
                    let base_len = host.scratch_len(&base_name)?.ok_or_else(|| {
                        domain_error(NativeErrorCode::Io, "Missing overlay base scratch file")
                    })?;
                    let base = ScratchSource {
                        host,
                        name: &base_name,
                    };
                    let write_result = (|| -> Result<()> {
                        let mut out =
                            std::io::BufWriter::with_capacity(1 << 20, host.create(output_name)?);
                        base.copy_range(0, base_len, &mut out)?;
                        out.write_all(revision)?;
                        out.flush()?;
                        Ok(())
                    })();
                    if write_result.is_err() {
                        let _ = host.remove(output_name);
                    }
                    write_result?;
                    let _ = host.remove(&base_name);
                    Ok(())
                }
            },
        );
        match streamed {
            Ok(Some((_, report))) => Ok(report),
            Err(error) => {
                let _ = host.remove(&base_name);
                Err(error)
            }
            Ok(None) => {
                let _ = host.remove(&base_name);
                let fallback = (|| -> Result<Vec<u8>> {
                    let mut staged: Option<(Box<dyn Write + '_>, u64)> = None;
                    let mut unused_sink = std::io::sink();
                    let (_, report) = crate::overlay_sources::overlay_text_to_sink_with_limit(
                        || target,
                        target_len,
                        || self.data,
                        self.len,
                        || target,
                        plan,
                        &mut unused_sink,
                        |at, revision| {
                            let (writer, written) = match &mut staged {
                                Some(pair) => pair,
                                slot => {
                                    let mut out = host.create(output_name)?;
                                    target.copy_range(0, target_len, &mut out)?;
                                    slot.insert((out, target_len))
                                }
                            };
                            if *written != at {
                                return Err("Scan overlay append offset mismatch".into());
                            }
                            writer.write_all(revision)?;
                            writer.flush()?;
                            *written = written
                                .checked_add(revision.len() as u64)
                                .ok_or("Scan overlay output size overflow")?;
                            Ok(revision.to_vec())
                        },
                        0,
                    )?;
                    if let Some((mut writer, _)) = staged {
                        writer.flush()?;
                    }
                    Ok(report)
                })();
                if fallback.is_err() {
                    let _ = host.remove(output_name);
                }
                fallback
            }
        }
    }
}

#[cfg(test)]
mod scan_source_tests {
    use super::ScanSource;

    #[test]
    fn slices_of_one_source_equal_slices_of_a_source_opened_for_each_page() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/electron/document-ops-cleanup-two.pdf"
        ))
        .unwrap();
        let mut kept = ScanSource::open(&bytes).unwrap();
        for page in [2, 1, 2] {
            let fresh = ScanSource::open(&bytes)
                .unwrap()
                .slice(page, 1 << 26)
                .unwrap();
            assert!(kept.slice(page, 1 << 26).unwrap() == fresh, "page {page}");
        }
        assert!(kept.slice(3, 1 << 26).is_err());
        assert!(kept.slice(1, 1 << 26).is_ok());
    }
}
