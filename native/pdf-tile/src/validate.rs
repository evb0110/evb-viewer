use std::borrow::Cow;
use std::collections::HashSet;

use evb_native_support::{NativeError, NativeErrorCode};
use hayro::hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier, Stream};
use hayro::hayro_syntax::page::{Page, Resources};
use hayro::kurbo::Affine;
use miniz_oxide::inflate::core::{decompress, DecompressorOxide};
use miniz_oxide::inflate::TINFLStatus;

use crate::{
    MAX_CONTENT_STREAMS, MAX_CONTENT_STREAM_BYTES, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_PIXELS,
    MAX_RESOURCE_DEPTH, MAX_RESOURCE_OBJECTS, MAX_STREAM_FILTERS, MAX_TILE_DIMENSION,
    MAX_TILE_PIXELS, MAX_TOTAL_DECODED_BYTES, MAX_TOTAL_IMAGE_DECODED_BYTES,
};

const MIN_ABS_DETERMINANT: f64 = 1e-18;
const INFLATE_RING_BYTES: usize = 32 * 1024;

pub(crate) fn invalid_request(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::InvalidRequest, message)
}

pub(crate) fn too_large(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::TooLarge, message)
}

pub(crate) fn validate_dimensions(width: u32, height: u32) -> Result<(u16, u16), NativeError> {
    if width == 0 || height == 0 || width > MAX_TILE_DIMENSION || height > MAX_TILE_DIMENSION {
        return Err(invalid_request(format!(
            "Invalid tile dimensions {width}x{height} (each axis must be in 1..={MAX_TILE_DIMENSION})"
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

struct ResourceBudget {
    visited_streams: HashSet<ObjectIdentifier>,
    visited_dicts: HashSet<ObjectIdentifier>,
    visited_nodes: usize,
    total_decoded_bytes: usize,
    total_image_decoded_bytes: usize,
    max_image_pixels: u64,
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

/// Returns the largest image area to guide rasterizer scratch reuse.
pub(crate) fn validate_page_resources(page: &Page<'_>) -> Result<u64, NativeError> {
    let mut budget = ResourceBudget::new();
    validate_page_contents(page.raw(), &mut budget)?;
    validate_resources(page.resources(), 0, &mut budget)?;
    Ok(budget.max_image_pixels)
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
                let len = validate_stream_decompression(&stream, MAX_CONTENT_STREAM_BYTES, false)?;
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
                    let len = validate_stream_decompression(&stream, remaining, false)?;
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
    scan_xobjects(&resources.x_objects, depth, budget)?;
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
        scan_xobjects(&xobjects, depth, budget)?;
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
        scan_color_spaces(&color_spaces, depth, budget)?;
    }
    Ok(())
}

fn scan_xobjects(
    xobjects: &Dict<'_>,
    depth: u32,
    budget: &mut ResourceBudget,
) -> Result<(), NativeError> {
    ResourceBudget::enter_depth(depth)?;
    for name in xobjects.keys() {
        if let Some(stream) = xobjects.get::<Stream<'_>>(name) {
            scan_xobject_stream(&stream, depth + 1, budget)?;
        }
    }
    Ok(())
}

fn scan_xobject_stream(
    stream: &Stream<'_>,
    depth: u32,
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
            budget.max_image_pixels = budget.max_image_pixels.max(check_image_dict(dict)?);
            let decoded_len = validate_stream_decompression(stream, MAX_IMAGE_DECODED_BYTES, true)?;
            budget.charge_image_decoded(decoded_len)?;
            if let Some(smask) = dict.get::<Stream<'_>>(b"SMask") {
                scan_xobject_stream(&smask, depth + 1, budget)?;
            }
            if let Some(mask) = dict.get::<Stream<'_>>(b"Mask") {
                scan_xobject_stream(&mask, depth + 1, budget)?;
            }
            if let Some(cs) = dict.get::<Object<'_>>(b"ColorSpace") {
                scan_color_space_object(&cs, depth + 1, budget)?;
            }
        }
        Some(b"Form") => {
            let decoded_len =
                validate_stream_decompression(stream, MAX_CONTENT_STREAM_BYTES, false)?;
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
                validate_stream_decompression(stream, MAX_CONTENT_STREAM_BYTES, false)?;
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
                        validate_stream_decompression(&stream, MAX_CONTENT_STREAM_BYTES, false)?;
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
            if let Some(smask) = gs.get::<Dict<'_>>(b"SMask") {
                if let Some(group_form) = smask.get::<Stream<'_>>(b"G") {
                    scan_xobject_stream(&group_form, depth + 1, budget)?;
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
    let decoded_len = validate_stream_decompression(stream, max_bytes, false)?;
    budget.charge_decoded(decoded_len)
}

fn check_image_dict(dict: &Dict<'_>) -> Result<u64, NativeError> {
    let width = dict
        .get::<u32>(b"Width")
        .or_else(|| dict.get::<u32>(b"W"))
        .unwrap_or(0);
    let height = dict
        .get::<u32>(b"Height")
        .or_else(|| dict.get::<u32>(b"H"))
        .unwrap_or(0);
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_IMAGE_PIXELS {
        return Err(too_large(format!(
            "Embedded image resource {width}x{height} ({pixels} px) exceeds the {MAX_IMAGE_PIXELS} px ceiling"
        )));
    }
    Ok(pixels)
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

fn parse_stream_filters(dict: &Dict<'_>) -> Result<Vec<StreamFilter>, NativeError> {
    let mut filters = Vec::new();
    if let Some(name) = dict
        .get::<Name<'_>>(b"F")
        .or_else(|| dict.get::<Name<'_>>(b"Filter"))
    {
        if let Some(filter) = StreamFilter::from_name(name.as_ref()) {
            filters.push(filter);
        }
    } else if let Some(array) = dict
        .get::<Array<'_>>(b"F")
        .or_else(|| dict.get::<Array<'_>>(b"Filter"))
    {
        for name in array.iter::<Name<'_>>() {
            if filters.len() >= MAX_STREAM_FILTERS {
                return Err(too_large(format!(
                    "PDF stream filter chain exceeds the {MAX_STREAM_FILTERS}-filter ceiling"
                )));
            }
            if let Some(filter) = StreamFilter::from_name(name.as_ref()) {
                filters.push(filter);
            }
        }
    }
    Ok(filters)
}

fn validate_stream_decompression(
    stream: &Stream<'_>,
    max_decoded_bytes: usize,
    is_image: bool,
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
    if filters.len() > MAX_STREAM_FILTERS {
        return Err(too_large(format!(
            "PDF stream filter chain length {} exceeds the {MAX_STREAM_FILTERS}-filter ceiling",
            filters.len()
        )));
    }

    let mut expanding_count = 0usize;
    for &filter in &filters {
        if matches!(
            filter,
            StreamFilter::Flate | StreamFilter::Lzw | StreamFilter::RunLength
        ) {
            expanding_count += 1;
        }
    }
    if expanding_count > 1 {
        return Err(too_large(
            "Chained expanding PDF stream filters are not allowed",
        ));
    }

    if is_image && filters.contains(&StreamFilter::CcittFax) {
        check_ccitt_params(dict)?;
    }

    let raw = stream.raw_data();
    let mut data: Cow<'_, [u8]> = raw;

    for (index, &filter) in filters.iter().enumerate() {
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
                return measure_flate_bounded(&data, max_decoded_bytes);
            }
            StreamFilter::RunLength => {
                return measure_run_length_bounded(&data, max_decoded_bytes);
            }
            StreamFilter::Lzw => {
                let early_change = filter_early_change(dict, index);
                return measure_lzw_bounded(&data, early_change, max_decoded_bytes);
            }
            StreamFilter::Dct
            | StreamFilter::Jpx
            | StreamFilter::Jbig2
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

fn check_ccitt_params(dict: &Dict<'_>) -> Result<(), NativeError> {
    let check_one = |params: &Dict<'_>| -> Result<(), NativeError> {
        let columns = params.get::<u32>(b"Columns").unwrap_or(1728);
        let rows = params.get::<u32>(b"Rows").unwrap_or(0);
        let pixels = u64::from(columns) * u64::from(rows);
        if pixels > MAX_IMAGE_PIXELS {
            return Err(too_large(format!(
                "CCITT image parameters {columns}x{rows} ({pixels} px) exceed the {MAX_IMAGE_PIXELS} px ceiling"
            )));
        }
        Ok(())
    };

    if let Some(params) = dict
        .get::<Dict<'_>>(b"DP")
        .or_else(|| dict.get::<Dict<'_>>(b"DecodeParms"))
    {
        check_one(&params)?;
    } else if let Some(params_array) = dict
        .get::<Array<'_>>(b"DP")
        .or_else(|| dict.get::<Array<'_>>(b"DecodeParms"))
    {
        for params in params_array.filter_iter::<Dict<'_>>() {
            check_one(&params)?;
        }
    }
    Ok(())
}

fn filter_early_change(dict: &Dict<'_>, filter_index: usize) -> bool {
    let params = dict
        .get::<Dict<'_>>(b"DP")
        .or_else(|| dict.get::<Dict<'_>>(b"DecodeParms"))
        .or_else(|| {
            dict.get::<Array<'_>>(b"DP")
                .or_else(|| dict.get::<Array<'_>>(b"DecodeParms"))
                .and_then(|array| {
                    array
                        .iter::<Object<'_>>()
                        .nth(filter_index)
                        .and_then(|obj| obj.into_dict())
                })
        });

    params
        .and_then(|p| p.get::<u8>(b"EarlyChange"))
        .map(|value| value != 0)
        .unwrap_or(true)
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

fn measure_flate_bounded(data: &[u8], max_bytes: usize) -> Result<usize, NativeError> {
    let mut input = zlib_body(data).unwrap_or(data);
    let mut decompressor = Box::<DecompressorOxide>::default();
    let mut ring = vec![0u8; INFLATE_RING_BYTES];
    let mut out_pos = 0usize;
    let mut total_out = 0usize;

    loop {
        let (status, consumed, produced) =
            decompress(&mut decompressor, input, &mut ring, out_pos, 0);
        total_out = total_out.saturating_add(produced);
        if total_out > max_bytes {
            return Err(too_large(format!(
                "FlateDecode stream exceeds the {max_bytes}-byte decompression ceiling"
            )));
        }
        input = input.get(consumed..).unwrap_or_default();
        out_pos = (out_pos + produced) & (INFLATE_RING_BYTES - 1);

        if status != TINFLStatus::HasMoreOutput {
            break;
        }
        if consumed == 0 && produced == 0 {
            break;
        }
    }

    Ok(total_out)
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

    let mut bit_pos: usize = 0;
    let total_bits = data.len().saturating_mul(8);
    let adjust = usize::from(early_change);

    loop {
        let code_bits = if next_code + adjust < 512 {
            9
        } else if next_code + adjust < 1024 {
            10
        } else if next_code + adjust < 2048 {
            11
        } else {
            12
        };

        if bit_pos.saturating_add(code_bits) > total_bits {
            break;
        }

        let mut code = 0usize;
        for _ in 0..code_bits {
            let byte = data[bit_pos >> 3];
            let bit = (byte >> (7 - (bit_pos & 7))) & 1;
            code = (code << 1) | usize::from(bit);
            bit_pos += 1;
        }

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
