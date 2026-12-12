use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use evb_native_support::{NativeError, NativeErrorCode};
use hayro::hayro_interpret::CacheKey;
use hayro::hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier, Stream};
use hayro::hayro_syntax::page::{Page, Resources};
use hayro::kurbo::Affine;
use miniz_oxide::inflate::core::inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
use miniz_oxide::inflate::core::{decompress, DecompressorOxide};
use miniz_oxide::inflate::TINFLStatus;

use crate::image_cache::{PageImageMetadata, PredecodedFlate, MAX_PREDECODED_FLATE_BYTES};
use crate::{
    MAX_CONTENT_STREAMS, MAX_CONTENT_STREAM_BYTES, MAX_FAX_PIXELS, MAX_FLATE_SCAN_SAMPLES,
    MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_PIXELS, MAX_LARGE_SCAN_SIBLING_PIXELS, MAX_RESOURCE_DEPTH,
    MAX_RESOURCE_OBJECTS, MAX_STREAM_FILTERS, MAX_TILE_HEIGHT, MAX_TILE_PIXELS, MAX_TILE_WIDTH,
    MAX_TOTAL_DECODED_BYTES, MAX_TOTAL_IMAGE_DECODED_BYTES,
};

const MIN_ABS_DETERMINANT: f64 = 1e-18;
const INFLATE_RING_BYTES: usize = 32 * 1024;
/// Only pre-inflate Flate image streams of at least 64 KiB during `OP_OPEN`.
const MIN_PREDECODE_FLATE_BYTES: usize = 64 * 1024;

pub(crate) fn invalid_request(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::InvalidRequest, message)
}

pub(crate) fn too_large(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::TooLarge, message)
}

pub(crate) fn validate_dimensions(width: u32, height: u32) -> Result<(u16, u16), NativeError> {
    if width == 0 || height == 0 || width > MAX_TILE_WIDTH || height > MAX_TILE_HEIGHT {
        return Err(invalid_request(format!(
            "Invalid tile dimensions {width}x{height} (expected 1..={MAX_TILE_WIDTH} by 1..={MAX_TILE_HEIGHT})"
        )));
    }

    let pixels = u64::from(width) * u64::from(height);
    if pixels > u64::from(MAX_TILE_PIXELS) {
        return Err(too_large(format!(
            "Tile {width}x{height} ({pixels} px) exceeds the {MAX_TILE_PIXELS} px ceiling"
        )));
    }

    Ok((width as u16, height as u16))
}

pub(crate) fn validate_matrix(matrix: [f64; 6]) -> Result<Affine, NativeError> {
    if !matrix.iter().all(|value| value.is_finite()) {
        return Err(invalid_request(
            "PDF-to-target affine matrix contains non-finite values",
        ));
    }

    let det = matrix[0] * matrix[3] - matrix[1] * matrix[2];
    if !det.is_finite() {
        return Err(invalid_request(
            "PDF-to-target affine matrix determinant is non-finite",
        ));
    }
    if det.abs() < MIN_ABS_DETERMINANT {
        return Err(invalid_request("PDF-to-target affine matrix is singular"));
    }

    Ok(Affine::new(matrix))
}

pub(crate) struct PageValidation {
    pub image_meta: PageImageMetadata,
    pub predecoded_flate: Vec<PredecodedFlate>,
}

struct ResourceBudget {
    visited_streams: HashSet<ObjectIdentifier>,
    visited_dicts: HashSet<ObjectIdentifier>,
    visited_nodes: usize,
    total_decoded_bytes: usize,
    total_image_decoded_bytes: usize,
    max_image_pixels: u64,
    large_flate_scan: Option<ObjectIdentifier>,
    has_transfer_functions: bool,
    has_form_color_spaces: bool,
    predecoded_flate: Vec<PredecodedFlate>,
    predecoded_bytes: usize,
}

impl ResourceBudget {
    fn new() -> Self {
        Self {
            visited_streams: HashSet::new(),
            visited_dicts: HashSet::new(),
            visited_nodes: 0,
            total_decoded_bytes: 0,
            total_image_decoded_bytes: 0,
            max_image_pixels: 0,
            large_flate_scan: None,
            has_transfer_functions: false,
            has_form_color_spaces: false,
            predecoded_flate: Vec::new(),
            predecoded_bytes: 0,
        }
    }

    fn enter_depth(depth: u32) -> Result<(), NativeError> {
        if depth > MAX_RESOURCE_DEPTH {
            return Err(too_large(format!(
                "PDF page resource nesting exceeds the {MAX_RESOURCE_DEPTH}-level ceiling"
            )));
        }
        Ok(())
    }

    fn visit_node(&mut self) -> Result<(), NativeError> {
        self.visited_nodes = self.visited_nodes.saturating_add(1);
        if self.visited_nodes > MAX_RESOURCE_OBJECTS {
            return Err(too_large(format!(
                "PDF page resource graph exceeds the {MAX_RESOURCE_OBJECTS}-object ceiling"
            )));
        }
        Ok(())
    }

    fn enter_dict(&mut self, dict: &Dict<'_>) -> Result<bool, NativeError> {
        if let Some(id) = dict.obj_id() {
            if !self.visited_dicts.insert(id) {
                return Ok(false);
            }
        }
        self.visit_node()?;
        Ok(true)
    }

    fn enter_stream(&mut self, stream: &Stream<'_>) -> Result<bool, NativeError> {
        if let Some(id) = stream.dict().obj_id() {
            if !self.visited_streams.insert(id) {
                return Ok(false);
            }
        }
        self.visit_node()?;
        Ok(true)
    }

    fn charge_decoded(&mut self, bytes: usize) -> Result<(), NativeError> {
        let next = self
            .total_decoded_bytes
            .checked_add(bytes)
            .ok_or_else(|| too_large("Decoded PDF resource bytes overflowed"))?;
        if next > MAX_TOTAL_DECODED_BYTES {
            return Err(too_large(format!(
                "Decoded PDF page resource streams exceed the {MAX_TOTAL_DECODED_BYTES}-byte ceiling"
            )));
        }
        self.total_decoded_bytes = next;
        Ok(())
    }

    fn charge_image_decoded(&mut self, bytes: usize) -> Result<(), NativeError> {
        let next = self
            .total_image_decoded_bytes
            .checked_add(bytes)
            .ok_or_else(|| too_large("Decoded PDF image stream bytes overflowed"))?;
        if next > MAX_TOTAL_IMAGE_DECODED_BYTES {
            return Err(too_large(format!(
                "Decoded PDF image streams exceed the {MAX_TOTAL_IMAGE_DECODED_BYTES}-byte ceiling"
            )));
        }
        self.total_image_decoded_bytes = next;
        Ok(())
    }
}

/// Validate page resources and return metadata plus any pre-decoded Flate image bytes.
pub(crate) fn validate_page_resources(page: &Page<'_>) -> Result<PageValidation, NativeError> {
    let mut budget = ResourceBudget::new();
    validate_page_contents(page.raw(), &mut budget)?;
    validate_resources(page.resources(), 0, &mut budget)?;
    if (budget.max_image_pixels > MAX_IMAGE_PIXELS || budget.large_flate_scan.is_some())
        && !bounded_scan_draws(page, budget.large_flate_scan)
    {
        return Err(too_large(
            "High-resolution scan requires one direct image draw on a bounded page",
        ));
    }
    let page_colors = &page.resources().color_spaces;
    let image_meta = PageImageMetadata {
        has_transfer_functions: budget.has_transfer_functions,
        has_form_color_spaces: budget.has_form_color_spaces,
        has_default_gray: page_colors.contains_key(b"DefaultGray"),
        has_default_rgb: page_colors.contains_key(b"DefaultRGB"),
    };
    Ok(PageValidation {
        image_meta,
        predecoded_flate: budget.predecoded_flate,
    })
}

// Only simple graphics state can accompany a large scan. In particular,
// no state may run a transfer function, select a font, or paint a soft mask.
fn simple_scan_state(state: &Dict<'_>) -> bool {
    state.keys().all(|key| match key.as_ref() {
        b"Type" | b"LW" | b"LC" | b"LJ" | b"ML" | b"D" | b"RI" | b"FL" | b"SM" | b"SA" | b"BM"
        | b"CA" | b"ca" | b"OP" | b"op" | b"OPM" | b"AIS" | b"TK" => true,
        b"SMask" => state.get::<Name<'_>>(&key).as_deref() == Some(b"None"),
        b"TR" | b"TR2" => matches!(
            state.get::<Name<'_>>(&key).as_deref(),
            Some(b"Identity" | b"Default")
        ),
        _ => false,
    })
}

// Count a small sibling together with its mask on each draw. Leave images
// with separate codec-level bitmap dimensions (fax and JBIG2) out of this
// exception so their dictionary alone cannot understate the pixel cost.
fn sibling_pixels(dict: &Dict<'_>) -> Option<u64> {
    let pixels = |d: &Dict<'_>| {
        let (w, h) = image_dimensions(d);
        if w == 0
            || h == 0
            || w.max(h) > u32::from(u16::MAX)
            || d.get::<Name<'_>>(b"Subtype").as_deref() != Some(b"Image")
            || parse_stream_filters(d)
                .ok()?
                .iter()
                .any(|(f, _)| !matches!(f, StreamFilter::Dct | StreamFilter::Flate))
        {
            return None;
        }
        Some(u64::from(w) * u64::from(h))
    };
    let mut total = pixels(dict)?;
    for key in [b"Mask".as_slice(), b"SMask"] {
        if let Some(mask) = dict.get::<Stream<'_>>(key) {
            let d = mask.dict();
            if d.contains_key(b"Mask") || d.contains_key(b"SMask") {
                return None;
            }
            total += pixels(d)?;
        }
    }
    (total <= MAX_LARGE_SCAN_SIBLING_PIXELS).then_some(total)
}

// Large faxes remain standalone. A Flate scan may share a page with small
// images. Charge by object identity, including aliases and repeated draws.
fn bounded_scan_draws(page: &Page<'_>, flate: Option<ObjectIdentifier>) -> bool {
    let res = page.resources();
    if !res.patterns.is_empty()
        || res.fonts.keys().any(|name| {
            !matches!(
                res.fonts
                    .get::<Dict<'_>>(name)
                    .and_then(|f| f.get::<Name<'_>>(b"Subtype"))
                    .as_deref(),
                Some(b"Type0" | b"Type1" | b"TrueType")
            )
        })
    {
        return false;
    }
    if flate.is_none()
        && (res.x_objects.len() != 1
            || !res.ext_g_states.is_empty()
            || res.color_spaces.contains_key(b"DefaultGray")
            || page.raw().get::<Stream<'_>>(b"Contents").is_none())
    {
        return false;
    }
    if !res.ext_g_states.keys().all(|name| {
        res.ext_g_states
            .get::<Dict<'_>>(name)
            .is_some_and(|s| simple_scan_state(&s))
    }) {
        return false;
    }
    let mut siblings = HashMap::new();
    for name in res.x_objects.keys() {
        let Some(stream) = res.x_objects.get::<Stream<'_>>(name) else {
            return false;
        };
        let dict = stream.dict();
        let Some(id) = dict.obj_id() else {
            return false;
        };
        if flate.is_some_and(|scan| scan != id) {
            let Some(cost) = sibling_pixels(dict) else {
                return false;
            };
            siblings.insert(id, cost);
        }
    }
    let mut painted = false;
    let mut remaining = MAX_LARGE_SCAN_SIBLING_PIXELS;
    let mut ops = page.operations();
    while let Some(op) = ops.next() {
        match &**op.operator {
            b"BI" => return false,
            b"Do" => {
                let mut operands = op.operands();
                let (Some(Object::Name(name)), None) = (operands.next(), operands.next()) else {
                    return false;
                };
                let Some(stream) = res.x_objects.get::<Stream<'_>>(name.as_ref()) else {
                    return false;
                };
                let Some(id) = stream.dict().obj_id() else {
                    return false;
                };
                if let Some(&cost) = siblings.get(&id) {
                    let Some(left) = remaining.checked_sub(cost) else {
                        return false;
                    };
                    remaining = left;
                } else if painted {
                    return false;
                } else {
                    painted = true;
                }
            }
            _ => {}
        }
    }
    painted
}

fn validate_page_contents(
    page_dict: &Dict<'_>,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    let Some(contents) = page_dict.get::<Object<'_>>(b"Contents") else {
        return Ok(());
    };
    let mut total_content_bytes = 0usize;
    match contents {
        Object::Stream(stream) => {
            if budget.enter_stream(&stream)? {
                let len = validate_stream_decompression(&stream, MAX_CONTENT_STREAM_BYTES, None)?;
                total_content_bytes = total_content_bytes.saturating_add(len);
                budget.charge_decoded(len)?;
            }
        }
        Object::Array(array) => {
            let mut stream_count = 0usize;
            for stream in array.filter_iter::<Stream<'_>>() {
                stream_count += 1;
                if stream_count > MAX_CONTENT_STREAMS {
                    return Err(too_large(format!(
                        "PDF page content stream array exceeds the {MAX_CONTENT_STREAMS}-stream ceiling"
                    )));
                }
                if budget.enter_stream(&stream)? {
                    let remaining = MAX_CONTENT_STREAM_BYTES.saturating_sub(total_content_bytes);
                    let len = validate_stream_decompression(&stream, remaining, None)?;
                    total_content_bytes = total_content_bytes.saturating_add(len);
                    budget.charge_decoded(len)?;
                }
            }
        }
        _ => {}
    }

    if total_content_bytes > MAX_CONTENT_STREAM_BYTES {
        return Err(too_large(format!(
            "Decoded page content stream ({total_content_bytes} bytes) exceeds the {MAX_CONTENT_STREAM_BYTES}-byte ceiling"
        )));
    }
    Ok(())
}

fn validate_resources(
    resources: &Resources<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    scan_xobjects(
        &resources.x_objects,
        depth,
        Some(&resources.color_spaces),
        budget,
    )?;
    scan_patterns(&resources.patterns, depth, budget)?;
    scan_ext_g_states(&resources.ext_g_states, depth, budget)?;
    scan_fonts(&resources.fonts, depth, budget)?;
    scan_shadings(&resources.shadings, depth, budget)?;
    scan_color_spaces(&resources.color_spaces, depth, budget)?;
    Ok(())
}

fn validate_resources_dict(
    resources: &Dict<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    if !budget.enter_dict(resources)? {
        return Ok(());
    }
    if let Some(xobjects) = resources.get::<Dict<'_>>(b"XObject") {
        scan_xobjects(&xobjects, depth, None, budget)?;
    }
    if let Some(patterns) = resources.get::<Dict<'_>>(b"Pattern") {
        scan_patterns(&patterns, depth, budget)?;
    }
    if let Some(ext_g_states) = resources.get::<Dict<'_>>(b"ExtGState") {
        scan_ext_g_states(&ext_g_states, depth, budget)?;
    }
    if let Some(fonts) = resources.get::<Dict<'_>>(b"Font") {
        scan_fonts(&fonts, depth, budget)?;
    }
    if let Some(shadings) = resources.get::<Dict<'_>>(b"Shading") {
        scan_shadings(&shadings, depth, budget)?;
    }
    if let Some(color_spaces) = resources.get::<Dict<'_>>(b"ColorSpace") {
        if !color_spaces.is_empty() {
            budget.has_form_color_spaces = true;
        }
        scan_color_spaces(&color_spaces, depth, budget)?;
    }
    Ok(())
}

fn scan_xobjects(
    xobjects: &Dict<'_>,
    depth: u32,
    page_color_spaces: Option<&Dict<'_>>,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    for name in xobjects.keys() {
        if let Some(stream) = xobjects.get::<Stream<'_>>(name) {
            scan_xobject_stream(&stream, depth + 1, page_color_spaces, budget)?;
        }
    }
    Ok(())
}

fn scan_xobject_stream(
    stream: &Stream<'_>,
    depth: u32,
    page_colors: Option<&Dict<'_>>,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    if !budget.enter_stream(stream)? {
        return Ok(());
    }

    let dict = stream.dict();
    let subtype = dict.get::<Name<'_>>(b"Subtype");
    match subtype.as_deref() {
        Some(b"Image") => {
            budget.max_image_pixels = budget.max_image_pixels.max(check_image_dict(dict, depth)?);
            let limit = if depth == 1 && budget.large_flate_scan.is_none() {
                page_colors
                    .and_then(|colors| flate_scan_bytes(dict, colors))
                    .filter(|len| {
                        *len <= MAX_TOTAL_IMAGE_DECODED_BYTES - budget.total_image_decoded_bytes
                    })
                    .unwrap_or(MAX_IMAGE_DECODED_BYTES)
            } else {
                MAX_IMAGE_DECODED_BYTES
            };
            let decoded_len = validate_stream_decompression(stream, limit, Some(budget))?;
            if decoded_len > MAX_IMAGE_DECODED_BYTES {
                if decoded_len != limit {
                    return Err(too_large(
                        "Flate scan does not match its declared row dimensions",
                    ));
                }
                budget.large_flate_scan = Some(
                    dict.obj_id()
                        .ok_or_else(|| too_large("Large scan has no object identity"))?,
                );
            }
            budget.charge_image_decoded(decoded_len)?;
            if let Some(smask) = dict.get::<Stream<'_>>(b"SMask") {
                scan_xobject_stream(&smask, depth + 1, None, budget)?;
            }
            if let Some(mask) = dict.get::<Stream<'_>>(b"Mask") {
                scan_xobject_stream(&mask, depth + 1, None, budget)?;
            }
            if let Some(cs) = dict.get::<Object<'_>>(b"ColorSpace") {
                scan_color_space_object(&cs, depth + 1, budget)?;
            }
        }
        Some(b"Form") => {
            let decoded_len =
                validate_stream_decompression(stream, MAX_CONTENT_STREAM_BYTES, None)?;
            budget.charge_decoded(decoded_len)?;
            if let Some(res) = dict.get::<Dict<'_>>(b"Resources") {
                validate_resources_dict(&res, depth + 1, budget)?;
            }
            if let Some(group) = dict.get::<Dict<'_>>(b"Group") {
                if let Some(res) = group.get::<Dict<'_>>(b"Resources") {
                    validate_resources_dict(&res, depth + 1, budget)?;
                }
                if let Some(cs) = group.get::<Object<'_>>(b"CS") {
                    scan_color_space_object(&cs, depth + 1, budget)?;
                }
            }
        }
        _ => {
            let decoded_len =
                validate_stream_decompression(stream, MAX_CONTENT_STREAM_BYTES, None)?;
            budget.charge_decoded(decoded_len)?;
        }
    }

    Ok(())
}

fn scan_patterns(
    patterns: &Dict<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    for name in patterns.keys() {
        if let Some(object) = patterns.get::<Object<'_>>(name) {
            match object {
                Object::Stream(stream) => {
                    if !budget.enter_stream(&stream)? {
                        continue;
                    }
                    let decoded_len =
                        validate_stream_decompression(&stream, MAX_CONTENT_STREAM_BYTES, None)?;
                    budget.charge_decoded(decoded_len)?;
                    if let Some(res) = stream.dict().get::<Dict<'_>>(b"Resources") {
                        validate_resources_dict(&res, depth + 1, budget)?;
                    }
                }
                Object::Dict(dict) => {
                    if !budget.enter_dict(&dict)? {
                        continue;
                    }
                    if let Some(shading) = dict.get::<Object<'_>>(b"Shading") {
                        scan_shading_object(&shading, depth + 1, budget)?;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn scan_ext_g_states(
    ext_g_states: &Dict<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    for name in ext_g_states.keys() {
        if let Some(gs) = ext_g_states.get::<Dict<'_>>(name) {
            if !budget.enter_dict(&gs)? {
                continue;
            }
            for tr_key in [b"TR".as_slice(), b"TR2"] {
                if gs.contains_key(tr_key)
                    && !matches!(
                        gs.get::<Name<'_>>(tr_key).as_deref(),
                        Some(b"Identity" | b"Default")
                    )
                {
                    budget.has_transfer_functions = true;
                }
            }
            if let Some(smask) = gs.get::<Dict<'_>>(b"SMask") {
                if let Some(group_form) = smask.get::<Stream<'_>>(b"G") {
                    scan_xobject_stream(&group_form, depth + 1, None, budget)?;
                }
            }
        }
    }
    Ok(())
}

fn scan_fonts(
    fonts: &Dict<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    for name in fonts.keys() {
        if let Some(font) = fonts.get::<Dict<'_>>(name) {
            scan_font_dict(&font, depth + 1, budget)?;
        }
    }
    Ok(())
}

fn scan_font_dict(
    font: &Dict<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    if !budget.enter_dict(font)? {
        return Ok(());
    }

    if let Some(to_unicode) = font.get::<Stream<'_>>(b"ToUnicode") {
        scan_non_image_stream(&to_unicode, MAX_CONTENT_STREAM_BYTES, budget)?;
    }
    if let Some(descriptor) = font.get::<Dict<'_>>(b"FontDescriptor") {
        if budget.enter_dict(&descriptor)? {
            for key in [
                b"FontFile".as_slice(),
                b"FontFile2".as_slice(),
                b"FontFile3".as_slice(),
            ] {
                if let Some(font_stream) = descriptor.get::<Stream<'_>>(key) {
                    scan_non_image_stream(&font_stream, MAX_CONTENT_STREAM_BYTES, budget)?;
                }
            }
        }
    }
    if let Some(descendants) = font.get::<Array<'_>>(b"DescendantFonts") {
        for descendant in descendants.filter_iter::<Dict<'_>>() {
            scan_font_dict(&descendant, depth + 1, budget)?;
        }
    }
    if let Some(char_procs) = font.get::<Dict<'_>>(b"CharProcs") {
        if budget.enter_dict(&char_procs)? {
            for glyph_name in char_procs.keys() {
                if let Some(glyph_stream) = char_procs.get::<Stream<'_>>(glyph_name) {
                    scan_non_image_stream(&glyph_stream, MAX_CONTENT_STREAM_BYTES, budget)?;
                }
            }
        }
    }
    if let Some(res) = font.get::<Dict<'_>>(b"Resources") {
        validate_resources_dict(&res, depth + 1, budget)?;
    }

    Ok(())
}

fn scan_shadings(
    shadings: &Dict<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    for name in shadings.keys() {
        if let Some(shading) = shadings.get::<Object<'_>>(name) {
            scan_shading_object(&shading, depth + 1, budget)?;
        }
    }
    Ok(())
}

fn scan_shading_object(
    shading: &Object<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    match shading {
        Object::Stream(stream) => {
            scan_non_image_stream(stream, MAX_CONTENT_STREAM_BYTES, budget)?;
            if let Some(cs) = stream.dict().get::<Object<'_>>(b"ColorSpace") {
                scan_color_space_object(&cs, depth + 1, budget)?;
            }
        }
        Object::Dict(dict) => {
            if !budget.enter_dict(dict)? {
                return Ok(());
            }
            if let Some(cs) = dict.get::<Object<'_>>(b"ColorSpace") {
                scan_color_space_object(&cs, depth + 1, budget)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn scan_color_spaces(
    color_spaces: &Dict<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    for name in color_spaces.keys() {
        if let Some(cs) = color_spaces.get::<Object<'_>>(name) {
            scan_color_space_object(&cs, depth + 1, budget)?;
        }
    }
    Ok(())
}

fn scan_color_space_object(
    cs: &Object<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    let Object::Array(array) = cs else {
        return Ok(());
    };
    let mut iter = array.iter::<Object<'_>>();
    let Some(Object::Name(kind)) = iter.next() else {
        return Ok(());
    };
    match kind.as_ref() {
        b"ICCBased" => {
            if let Some(Object::Stream(profile)) = iter.next() {
                scan_non_image_stream(&profile, MAX_CONTENT_STREAM_BYTES, budget)?;
            }
        }
        b"Indexed" | b"I" => {
            if let Some(base) = iter.next() {
                scan_color_space_object(&base, depth + 1, budget)?;
            }
        }
        b"Separation" | b"DeviceN" => {
            let _name_or_names = iter.next();
            if let Some(alternate) = iter.next() {
                scan_color_space_object(&alternate, depth + 1, budget)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn scan_non_image_stream(
    stream: &Stream<'_>,
    max_bytes: usize,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    if !budget.enter_stream(stream)? {
        return Ok(());
    }
    let decoded_len = validate_stream_decompression(stream, max_bytes, None)?;
    budget.charge_decoded(decoded_len)
}

fn image_dimensions(dict: &Dict<'_>) -> (u32, u32) {
    let width = dict
        .get::<u32>(b"Width")
        .or_else(|| dict.get::<u32>(b"W"))
        .unwrap_or(0);
    let height = dict
        .get::<u32>(b"Height")
        .or_else(|| dict.get::<u32>(b"H"))
        .unwrap_or(0);
    (width, height)
}

fn check_image_dict(dict: &Dict<'_>, depth: u32) -> Result<u64, NativeError> {
    let (width, height) = image_dimensions(dict);
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_IMAGE_PIXELS
        && (depth != 1
            || pixels > MAX_FAX_PIXELS
            || width > u32::from(u16::MAX)
            || height > u32::from(u16::MAX)
            || !is_grayscale_fax(dict))
    {
        return Err(too_large(format!(
            "Embedded image resource {width}x{height} ({pixels} px) exceeds the {MAX_IMAGE_PIXELS} px ceiling"
        )));
    }
    Ok(pixels)
}

const DISALLOWED_SCAN_KEYS: &[&[u8]] = &[
    b"ImageMask",
    b"SMask",
    b"Mask",
    b"SMaskInData",
    b"F",
    b"IM",
    b"CS",
    b"D",
    b"BPC",
    b"DP",
    b"W",
    b"H",
];

fn has_unit_pairs(dict: &Dict<'_>, key: &[u8], channels: usize, allow_inverted: bool) -> bool {
    let Some(obj) = dict.get::<Object<'_>>(key) else {
        return !dict.contains_key(key);
    };
    let Object::Array(array) = obj else {
        return false;
    };
    let mut vals = array.iter::<Object<'_>>();
    let mut first = None;
    for _ in 0..channels {
        let (Some(Object::Number(a)), Some(Object::Number(b))) = (vals.next(), vals.next()) else {
            return false;
        };
        let pair = (a.as_f32(), b.as_f32());
        let ok = pair == (0.0, 1.0) || (allow_inverted && pair == (1.0, 0.0));
        if !ok || *first.get_or_insert(pair) != pair {
            return false;
        }
    }
    vals.next().is_none()
}

fn is_grayscale_fax(dict: &Dict<'_>) -> bool {
    dict.get::<Name<'_>>(b"Filter").as_deref() == Some(b"CCITTFaxDecode")
        && dict.get::<Name<'_>>(b"ColorSpace").as_deref() == Some(b"DeviceGray")
        && dict.get::<u32>(b"BitsPerComponent") == Some(1)
        && !DISALLOWED_SCAN_KEYS
            .iter()
            .any(|key| dict.contains_key(key))
        && has_unit_pairs(dict, b"Decode", 1, true)
}

fn single_item<'a>(array: &Array<'a>) -> Option<Object<'a>> {
    let mut iter = array.iter::<Object<'a>>();
    iter.next().filter(|_| iter.next().is_none())
}

fn scan_channels(dict: &Dict<'_>, colors: &Dict<'_>) -> Option<u32> {
    let array = match dict.get::<Object<'_>>(b"ColorSpace")? {
        Object::Name(name) => match name.as_ref() {
            b"DeviceRGB" => return (!colors.contains_key(b"DefaultRGB")).then_some(3),
            b"DeviceCMYK" => return (!colors.contains_key(b"DefaultCMYK")).then_some(4),
            b"DeviceGray" | b"RGB" | b"CMYK" | b"G" | b"Pattern" => return None,
            other => colors.get::<Array<'_>>(other)?,
        },
        Object::Array(array) => array,
        _ => return None,
    };
    let mut iter = array.iter::<Object<'_>>();
    let (Some(Object::Name(kind)), Some(Object::Stream(profile)), None) =
        (iter.next(), iter.next(), iter.next())
    else {
        return None;
    };
    if kind.as_ref() != b"ICCBased" {
        return None;
    }
    let profile = profile.dict();
    let n = profile.get::<u32>(b"N")?;
    let alt: &[u8] = match n {
        3 => b"DeviceRGB",
        4 => b"DeviceCMYK",
        _ => return None,
    };
    if profile.contains_key(b"Alternate")
        && profile.get::<Name<'_>>(b"Alternate").as_deref() != Some(alt)
    {
        return None;
    }
    has_unit_pairs(profile, b"Range", n as usize, false).then_some(n)
}

// Only a single Flate filter with unambiguous parameter pairing can exceed
// the general stream limit. Count the predictor byte on every PNG row.
fn flate_scan_bytes(dict: &Dict<'_>, colors: &Dict<'_>) -> Option<usize> {
    let (w, h) = image_dimensions(dict);
    let pixels = u64::from(w) * u64::from(h);
    if w.max(h) > u32::from(u16::MAX) || pixels * 4 + u64::from(h) <= MAX_IMAGE_DECODED_BYTES as u64
    {
        return None;
    }
    let ch = scan_channels(dict, colors)?;
    let channels = u64::from(ch);
    if pixels * channels > MAX_FLATE_SCAN_SAMPLES
        || dict.get::<u32>(b"BitsPerComponent") != Some(8)
        || DISALLOWED_SCAN_KEYS
            .iter()
            .any(|key| dict.contains_key(key))
        || !has_unit_pairs(dict, b"Decode", ch as usize, true)
    {
        return None;
    }
    let filter = dict.get::<Object<'_>>(b"Filter")?;
    let params = if dict.contains_key(b"DecodeParms") {
        Some(dict.get::<Object<'_>>(b"DecodeParms")?)
    } else {
        None
    };
    let params = match filter {
        Object::Name(name) if name.as_ref() == b"FlateDecode" => params,
        Object::Array(array) if matches!(single_item(&array), Some(Object::Name(name)) if name.as_ref() == b"FlateDecode") => {
            match params {
                Some(Object::Array(items)) => Some(single_item(&items)?),
                None | Some(Object::Null(_)) => None,
                _ => return None,
            }
        }
        _ => return None,
    };
    let params = match params {
        Some(Object::Dict(dict)) => dict,
        None | Some(Object::Null(_)) => Dict::default(),
        _ => return None,
    };
    let param = |k: &[u8], def| {
        if params.contains_key(k) {
            params.get::<u32>(k)
        } else {
            Some(def)
        }
    };
    let predictor = param(b"Predictor", 1)?;
    let (def_c, def_cols) = if predictor == 1 { (ch, w) } else { (1, 1) };
    if param(b"Colors", def_c)? != ch
        || param(b"BitsPerComponent", 8)? != 8
        || param(b"Columns", def_cols)? != w
    {
        return None;
    }
    let row_bytes = match predictor {
        1 | 2 => u64::from(w) * channels,
        10..=15 => u64::from(w) * channels + 1,
        _ => return None,
    };
    let expected = usize::try_from(u64::from(h) * row_bytes).ok()?;
    (expected > MAX_IMAGE_DECODED_BYTES).then_some(expected)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamFilter {
    AsciiHex,
    Ascii85,
    Lzw,
    Flate,
    RunLength,
    CcittFax,
    Jbig2,
    Dct,
    Jpx,
    Crypt,
}

impl StreamFilter {
    fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"ASCIIHexDecode" | b"AHx" => Some(Self::AsciiHex),
            b"ASCII85Decode" | b"A85" => Some(Self::Ascii85),
            b"LZWDecode" | b"LZW" => Some(Self::Lzw),
            b"FlateDecode" | b"Fl" => Some(Self::Flate),
            b"RunLengthDecode" | b"RL" => Some(Self::RunLength),
            b"CCITTFaxDecode" | b"CCF" => Some(Self::CcittFax),
            b"JBIG2Decode" => Some(Self::Jbig2),
            b"DCTDecode" | b"DCT" => Some(Self::Dct),
            b"JPXDecode" => Some(Self::Jpx),
            b"Crypt" => Some(Self::Crypt),
            _ => None,
        }
    }
}

// Use the same parameter pairing as hayro: a single name takes a dictionary,
// while each filter array slot takes the dictionary at that exact index.
fn parse_stream_filters<'a>(dict: &Dict<'a>) -> Result<Vec<(StreamFilter, Dict<'a>)>, NativeError> {
    let mut filters = Vec::new();
    if let Some(name) = dict
        .get::<Name<'_>>(b"F")
        .or_else(|| dict.get::<Name<'_>>(b"Filter"))
    {
        if let Some(filter) = StreamFilter::from_name(name.as_ref()) {
            let params = dict
                .get::<Dict<'_>>(b"DP")
                .or_else(|| dict.get::<Dict<'_>>(b"DecodeParms"));
            filters.push((filter, params.unwrap_or_default()));
        }
    } else if let Some(array) = dict
        .get::<Array<'_>>(b"F")
        .or_else(|| dict.get::<Array<'_>>(b"Filter"))
    {
        let mut params = dict
            .get::<Array<'_>>(b"DP")
            .or_else(|| dict.get::<Array<'_>>(b"DecodeParms"))
            .map(|array| array.iter::<Object<'_>>());
        for (index, name) in array.iter::<Name<'_>>().enumerate() {
            if index >= MAX_STREAM_FILTERS {
                return Err(too_large(format!(
                    "PDF stream filter chain exceeds the {MAX_STREAM_FILTERS}-filter ceiling"
                )));
            }
            let param = params
                .as_mut()
                .and_then(|p| p.next())
                .and_then(Object::into_dict);
            if let Some(filter) = StreamFilter::from_name(name.as_ref()) {
                filters.push((filter, param.unwrap_or_default()));
            }
        }
    }
    Ok(filters)
}

fn validate_stream_decompression(
    stream: &Stream<'_>,
    max_decoded_bytes: usize,
    image_budget: Option<&mut ResourceBudget>,
) -> Result<usize, NativeError> {
    let dict = stream.dict();
    if matches!(
        dict.get::<Object<'_>>(b"F"),
        Some(Object::String(_) | Object::Dict(_))
    ) {
        return Err(invalid_request(
            "External PDF stream resources are not allowed",
        ));
    }

    let filters = parse_stream_filters(dict)?;
    let mut expanding = false;
    for (filter, params) in &filters {
        match filter {
            StreamFilter::Flate | StreamFilter::Lzw | StreamFilter::RunLength => {
                if expanding {
                    return Err(too_large(
                        "Chained expanding PDF stream filters are not allowed",
                    ));
                }
                expanding = true;
            }
            StreamFilter::CcittFax if image_budget.is_some() => check_ccitt_params(dict, params)?,
            _ => {}
        }
    }

    let raw = stream.raw_data();
    let mut data: Cow<'_, [u8]> = raw;

    let filter_count = filters.len();
    for (index, (filter, params)) in filters.into_iter().enumerate() {
        if index == 0 && filter == StreamFilter::Crypt {
            continue;
        }
        match filter {
            StreamFilter::AsciiHex => {
                data = Cow::Owned(decode_ascii_hex(&data));
            }
            StreamFilter::Ascii85 => {
                data = Cow::Owned(decode_ascii85(&data, max_decoded_bytes)?);
            }
            StreamFilter::Flate => {
                let capture_spec = if index + 1 == filter_count {
                    image_budget.as_deref().and_then(|budget| {
                        let remaining =
                            MAX_PREDECODED_FLATE_BYTES.saturating_sub(budget.predecoded_bytes);
                        flate_capture_spec(dict, &params, max_decoded_bytes, remaining)
                    })
                } else {
                    None
                };

                if let Some(spec) = capture_spec {
                    let (len, captured) =
                        measure_or_capture_flate(&data, max_decoded_bytes, spec.expected_bytes)?;
                    if let (Some(buf), Some(budget)) = (captured, image_budget) {
                        budget.predecoded_bytes = budget.predecoded_bytes.saturating_add(buf.len());
                        budget.predecoded_flate.push(PredecodedFlate {
                            cache_key: stream.cache_key(),
                            data: buf,
                            predictor: spec.predictor,
                            colors: spec.colors,
                            bits_per_component: spec.bits_per_component,
                            columns: spec.columns,
                        });
                    }
                    return Ok(len);
                }

                return measure_flate_bounded(&data, max_decoded_bytes);
            }
            StreamFilter::RunLength => {
                return measure_run_length_bounded(&data, max_decoded_bytes);
            }
            StreamFilter::Lzw => {
                let early_change = params.get::<u8>(b"EarlyChange") != Some(0);
                return measure_lzw_bounded(&data, early_change, max_decoded_bytes);
            }
            StreamFilter::Jbig2 => {
                if let Some(budget) = image_budget {
                    if let Some(globals) = params.get::<Stream<'_>>(b"JBIG2Globals") {
                        scan_non_image_stream(&globals, MAX_CONTENT_STREAM_BYTES, budget)?;
                    }
                    // The codec allocates its bitmap from PageInformation (and
                    // EndOfStripe for unknown heights), independently of the
                    // XObject dictionary. Parsing this header needs no symbol
                    // decoding or page-sized allocation.
                    if let Ok(page) =
                        hayro_jbig2::Page::new_embedded(&data, None, &Default::default())
                    {
                        let pixels = u64::from(page.width()) * u64::from(page.height());
                        if pixels > MAX_IMAGE_PIXELS {
                            return Err(too_large("JBIG2 bitmap exceeds the image pixel budget"));
                        }
                        budget.max_image_pixels = budget.max_image_pixels.max(pixels);
                    }
                }
                return Ok(0);
            }
            StreamFilter::Dct
            | StreamFilter::Jpx
            | StreamFilter::CcittFax
            | StreamFilter::Crypt => {
                return Ok(0);
            }
        }
    }

    if data.len() > max_decoded_bytes {
        return Err(too_large(format!(
            "PDF stream ({} bytes) exceeds the {max_decoded_bytes}-byte ceiling",
            data.len()
        )));
    }
    Ok(data.len())
}

fn check_ccitt_params(dict: &Dict<'_>, params: &Dict<'_>) -> Result<(), NativeError> {
    let (width, height) = image_dimensions(dict);
    let large = u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS;
    let limit = if large {
        MAX_FAX_PIXELS
    } else {
        MAX_IMAGE_PIXELS
    };
    let columns = params.get::<u32>(b"Columns").unwrap_or(1728);
    // Hayro uses the image height even when Rows is missing or smaller.
    let rows = height.max(params.get::<u32>(b"Rows").unwrap_or(0));
    if (large && columns != width) || u64::from(columns) * u64::from(rows) > limit {
        return Err(too_large(format!(
            "CCITT image parameters {columns}x{rows} exceed the image budget"
        )));
    }
    Ok(())
}

fn zlib_body(data: &[u8]) -> Option<&[u8]> {
    let [cmf, flg, body @ ..] = data else {
        return None;
    };
    let is_deflate = (cmf & 0x0f) == 0x08;
    let check_ok = ((u16::from(*cmf) << 8) | u16::from(*flg)) % 31 == 0;
    let no_dict = (flg & 0x20) == 0;
    if is_deflate && check_ok && no_dict {
        Some(body)
    } else {
        None
    }
}

struct FlateCaptureSpec {
    expected_bytes: usize,
    predictor: u32,
    colors: usize,
    bits_per_component: usize,
    columns: usize,
}

/// Check if an Image XObject's final `FlateDecode` stream should be captured during
/// `OP_OPEN` validation so `OP_RENDER` does not decompress it a second time.
fn flate_capture_spec(
    dict: &Dict<'_>,
    params: &Dict<'_>,
    max_decoded_bytes: usize,
    remaining_budget: usize,
) -> Option<FlateCaptureSpec> {
    dict.obj_id()?;
    if dict.contains_key(b"SMask")
        || dict.contains_key(b"Mask")
        || dict.contains_key(b"SMaskInData")
        || dict.contains_key(b"ImageMask")
        || dict.contains_key(b"IM")
    {
        return None;
    }

    let (w, h) = image_dimensions(dict);
    if w == 0 || h == 0 {
        return None;
    }

    let cs_name = dict
        .get::<Name<'_>>(b"ColorSpace")
        .or_else(|| dict.get::<Name<'_>>(b"CS"))?;
    let img_channels = match cs_name.as_ref() {
        b"DeviceGray" | b"G" => 1u32,
        b"DeviceRGB" | b"RGB" => 3u32,
        _ => return None,
    };

    let img_bpc = dict
        .get::<u32>(b"BitsPerComponent")
        .or_else(|| dict.get::<u32>(b"BPC"))?;
    if !matches!((img_channels, img_bpc), (1, 1) | (1, 8) | (3, 8)) {
        return None;
    }

    let predictor = params.get::<u32>(b"Predictor").unwrap_or(1);
    let (colors, bpc, columns, raw_row_bytes) = if predictor == 1 {
        let row_bytes = (u64::from(w) * u64::from(img_channels) * u64::from(img_bpc)).div_ceil(8);
        (1usize, 8usize, 1usize, row_bytes)
    } else if predictor == 2 || (10..=15).contains(&predictor) {
        let colors = params.get::<usize>(b"Colors").unwrap_or(1);
        let bpc = params.get::<usize>(b"BitsPerComponent").unwrap_or(8);
        let columns = params.get::<usize>(b"Columns").unwrap_or(1);
        if !matches!(bpc, 1 | 2 | 4 | 8 | 16) || colors == 0 || columns == 0 {
            return None;
        }
        let bpp = colors.checked_mul(bpc)?;
        let row_len = columns.checked_mul(bpp)?.div_ceil(8);
        if row_len == 0 {
            return None;
        }
        let raw_row = if predictor == 2 {
            row_len as u64
        } else {
            (row_len as u64).checked_add(1)?
        };
        (colors, bpc, columns, raw_row)
    } else {
        return None;
    };

    let expected_bytes = usize::try_from(u64::from(h).checked_mul(raw_row_bytes)?).ok()?;
    if expected_bytes < MIN_PREDECODE_FLATE_BYTES
        || expected_bytes > max_decoded_bytes
        || expected_bytes > remaining_budget
    {
        return None;
    }

    Some(FlateCaptureSpec {
        expected_bytes,
        predictor,
        colors,
        bits_per_component: bpc,
        columns,
    })
}

fn measure_or_capture_flate(
    data: &[u8],
    max_bytes: usize,
    expected_bytes: usize,
) -> Result<(usize, Option<Vec<u8>>), NativeError> {
    let mut input = zlib_body(data).unwrap_or(data);
    let mut decompressor = Box::<DecompressorOxide>::default();

    // Probe the first 64 KiB before committing to `expected_bytes` so truncated
    // streams with large declared dimensions never allocate full image buffers.
    let probe_len = expected_bytes.min(MIN_PREDECODE_FLATE_BYTES);
    let mut out = vec![0u8; probe_len];
    let mut total_out = 0usize;

    loop {
        let (status, consumed, produced) = decompress(
            &mut decompressor,
            input,
            &mut out,
            total_out,
            TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
        );
        total_out = total_out.saturating_add(produced);
        if total_out > max_bytes {
            return Err(too_large(format!(
                "FlateDecode stream exceeds the {max_bytes}-byte decompression ceiling"
            )));
        }
        input = input.get(consumed..).unwrap_or_default();

        if status != TINFLStatus::HasMoreOutput || (consumed == 0 && produced == 0) {
            if total_out > MAX_IMAGE_DECODED_BYTES && status != TINFLStatus::Done {
                return Err(too_large("Incomplete high-resolution Flate scan"));
            }
            if status == TINFLStatus::Done {
                out.truncate(total_out);
                return Ok((total_out, Some(out)));
            }
            return Ok((total_out, None));
        }

        if total_out == out.len() {
            if out.len() < expected_bytes {
                // Stream exceeded the 64 KiB probe: allocate exact `expected_bytes` once
                // to avoid power-of-two `realloc` spikes in WASM linear memory.
                let mut full = Vec::new();
                if full.try_reserve_exact(expected_bytes).is_err() {
                    drop(out);
                    return measure_flate_bounded(data, max_bytes).map(|len| (len, None));
                }
                full.resize(expected_bytes, 0);
                full[..total_out].copy_from_slice(&out[..total_out]);
                out = full;
            } else {
                // Stream produced more bytes than declared image dimensions: drop the capture
                // buffer and continue bounded ring-buffer validation with the exact 32 KiB window.
                let mut ring = vec![0u8; INFLATE_RING_BYTES];
                let window_start = total_out.saturating_sub(INFLATE_RING_BYTES);
                for (abs_idx, &byte) in out[window_start..total_out].iter().enumerate() {
                    let ring_idx = (window_start + abs_idx) & (INFLATE_RING_BYTES - 1);
                    ring[ring_idx] = byte;
                }
                drop(out);
                let out_pos = total_out & (INFLATE_RING_BYTES - 1);
                let final_len = finish_flate_ring(
                    &mut decompressor,
                    input,
                    &mut ring,
                    out_pos,
                    total_out,
                    max_bytes,
                )?;
                return Ok((final_len, None));
            }
        }
    }
}

fn finish_flate_ring(
    decompressor: &mut DecompressorOxide,
    mut input: &[u8],
    ring: &mut [u8],
    mut out_pos: usize,
    mut total_out: usize,
    max_bytes: usize,
) -> Result<usize, NativeError> {
    loop {
        let (status, consumed, produced) = decompress(decompressor, input, ring, out_pos, 0);
        total_out = total_out.saturating_add(produced);
        if total_out > max_bytes {
            return Err(too_large(format!(
                "FlateDecode stream exceeds the {max_bytes}-byte decompression ceiling"
            )));
        }
        input = input.get(consumed..).unwrap_or_default();
        out_pos = (out_pos + produced) & (INFLATE_RING_BYTES - 1);

        if status != TINFLStatus::HasMoreOutput || (consumed == 0 && produced == 0) {
            if total_out > MAX_IMAGE_DECODED_BYTES && status != TINFLStatus::Done {
                return Err(too_large("Incomplete high-resolution Flate scan"));
            }
            break;
        }
    }

    Ok(total_out)
}

fn measure_flate_bounded(data: &[u8], max_bytes: usize) -> Result<usize, NativeError> {
    let input = zlib_body(data).unwrap_or(data);
    let mut decompressor = Box::<DecompressorOxide>::default();
    let mut ring = vec![0u8; INFLATE_RING_BYTES];
    finish_flate_ring(&mut decompressor, input, &mut ring, 0, 0, max_bytes)
}

fn measure_run_length_bounded(data: &[u8], max_bytes: usize) -> Result<usize, NativeError> {
    let mut idx = 0usize;
    let mut total_out = 0usize;

    while idx < data.len() {
        let ctrl = data[idx];
        idx += 1;
        if ctrl == 128 {
            break;
        } else if ctrl < 128 {
            let count = usize::from(ctrl) + 1;
            let avail = data.len().saturating_sub(idx);
            let emitted = count.min(avail);
            total_out = total_out.saturating_add(emitted);
            idx = idx.saturating_add(emitted);
        } else {
            if idx >= data.len() {
                break;
            }
            let count = 257 - usize::from(ctrl);
            total_out = total_out.saturating_add(count);
            idx += 1;
        }
        if total_out > max_bytes {
            return Err(too_large(format!(
                "RunLengthDecode stream exceeds the {max_bytes}-byte decompression ceiling"
            )));
        }
    }

    Ok(total_out)
}

fn measure_lzw_bounded(
    data: &[u8],
    early_change: bool,
    max_bytes: usize,
) -> Result<usize, NativeError> {
    const CLEAR_TABLE: usize = 256;
    const EOD: usize = 257;
    const MAX_ENTRIES: usize = 4096;

    let mut lengths = [0u32; MAX_ENTRIES];
    for entry in lengths.iter_mut().take(256) {
        *entry = 1;
    }
    let mut next_code: usize = 258;
    let mut prev_len: u32 = 0;
    let mut total_out = 0usize;

    let mut bit_buf: u64 = 0;
    let mut bits_in_buf: u32 = 0;
    let mut byte_pos: usize = 0;
    let adjust = usize::from(early_change);

    loop {
        let code_bits: u32 = if next_code + adjust < 512 {
            9
        } else if next_code + adjust < 1024 {
            10
        } else if next_code + adjust < 2048 {
            11
        } else {
            12
        };

        if bits_in_buf < code_bits {
            if byte_pos + 4 <= data.len() {
                let word = u32::from_be_bytes([
                    data[byte_pos],
                    data[byte_pos + 1],
                    data[byte_pos + 2],
                    data[byte_pos + 3],
                ]);
                bit_buf = (bit_buf << 32) | u64::from(word);
                byte_pos += 4;
                bits_in_buf += 32;
            } else {
                while bits_in_buf < code_bits && byte_pos < data.len() {
                    bit_buf = (bit_buf << 8) | u64::from(data[byte_pos]);
                    byte_pos += 1;
                    bits_in_buf += 8;
                }
                if bits_in_buf < code_bits {
                    break;
                }
            }
        }

        bits_in_buf -= code_bits;
        let code = ((bit_buf >> bits_in_buf) & ((1u64 << code_bits) - 1)) as usize;

        if code == EOD {
            break;
        }
        if code == CLEAR_TABLE {
            next_code = 258;
            prev_len = 0;
            continue;
        }

        let emitted = if code < next_code {
            lengths[code]
        } else if code == next_code && prev_len > 0 {
            prev_len.saturating_add(1)
        } else {
            break;
        };

        total_out = total_out.saturating_add(emitted as usize);
        if total_out > max_bytes {
            return Err(too_large(format!(
                "LzwDecode stream exceeds the {max_bytes}-byte decompression ceiling"
            )));
        }

        if prev_len > 0 && next_code < MAX_ENTRIES {
            lengths[next_code] = prev_len.saturating_add(1);
            next_code += 1;
        }
        prev_len = emitted;
    }

    Ok(total_out)
}

fn decode_ascii_hex(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 1);
    let mut high: Option<u8> = None;
    for &byte in data {
        if byte == b'>' {
            break;
        }
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => continue,
        };
        if let Some(hi) = high.take() {
            out.push((hi << 4) | digit);
        } else {
            high = Some(digit);
        }
    }
    if let Some(hi) = high {
        out.push(hi << 4);
    }
    out
}

fn decode_ascii85(data: &[u8], max_bytes: usize) -> Result<Vec<u8>, NativeError> {
    let mut out = Vec::with_capacity(data.len().min(max_bytes));
    let mut tuple = [0u32; 5];
    let mut count = 0usize;
    let mut idx = 0usize;

    while idx < data.len() {
        let byte = data[idx];
        idx += 1;
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'~' {
            break;
        }
        if byte == b'z' && count == 0 {
            if out.len().saturating_add(4) > max_bytes {
                return Err(too_large(format!(
                    "ASCII85Decode stream exceeds the {max_bytes}-byte decompression ceiling"
                )));
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&byte) {
            continue;
        }
        tuple[count] = u32::from(byte - b'!');
        count += 1;
        if count == 5 {
            if out.len().saturating_add(4) > max_bytes {
                return Err(too_large(format!(
                    "ASCII85Decode stream exceeds the {max_bytes}-byte decompression ceiling"
                )));
            }
            let value = tuple.iter().fold(0u64, |acc, &d| acc * 85 + u64::from(d));
            if value <= u64::from(u32::MAX) {
                out.extend_from_slice(&(value as u32).to_be_bytes());
            }
            count = 0;
        }
    }

    if count > 1 {
        let tail_len = count - 1;
        if out.len().saturating_add(tail_len) > max_bytes {
            return Err(too_large(format!(
                "ASCII85Decode stream exceeds the {max_bytes}-byte decompression ceiling"
            )));
        }
        for slot in tuple.iter_mut().skip(count) {
            *slot = 84;
        }
        let value = tuple.iter().fold(0u64, |acc, &d| acc * 85 + u64::from(d));
        let bytes = (value.min(u64::from(u32::MAX)) as u32).to_be_bytes();
        out.extend_from_slice(&bytes[..tail_len]);
    }

    Ok(out)
}
