//! Metadata-only image commands and the separate range-backed RGBA sink.
//! Both check the same PDF resource and sample model before decoding.

use std::borrow::Cow;
use std::io::{BufWriter, Write};

use evb_image_codecs::pdf_image_samples::DecodedSamples;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};

use crate::viewer_paths::DrawCommand;
use crate::{domain_error, io_domain_error, ByteSource, NativeErrorCode, PdfObjectSource, Result};

use super::{validate_resource_name, Resources};
use crate::scan_cleanup_pdf::{
    canonical_transport_filter, catalog_has_non_device_output_intent, decode_polarity,
    decode_transport_stages, dict_has_or_unresolved_jbig2_globals, dictionary_value,
    has_default_color_space, has_embedded_opacity, image_bits, image_dimensions, image_filters,
    image_samples_read, interpolate, object_number, resolve_stream_with_id, resolved_dictionary,
    ResourceScope, SampleCompatibility, MAX_TRANSPORT_FILTER_STAGES,
};

/// Maximum length in bytes of a PDF `/XObject` resource name (PDF 1.7 Annex C).
pub const MAX_VIEWER_IMAGE_RESOURCE_NAME_BYTES: usize = 127;
/// Maximum `Do` image commands admitted on a single page.
pub const MAX_VIEWER_IMAGE_USES_PER_PAGE: usize = 512;
/// Maximum distinct `/Image` XObject resources admitted on a single page.
pub const MAX_VIEWER_UNIQUE_IMAGES_PER_PAGE: usize = 128;
/// Maximum width or height accepted for a single viewer image (matches Canvas2D safety cap).
pub const MAX_VIEWER_IMAGE_DIMENSION: u32 = 32_768;
pub(crate) const MAX_IMAGE_PIXELS: u64 = 16_777_216;
/// Maximum decompressed size of an `/Indexed` color-space lookup stream.
const MAX_INDEXED_LOOKUP_BYTES: usize = 64 * 1024;
/// Maximum bytes buffered before flushing RGBA8 rows to the host sink.
const SINK_BUF_CAPACITY: usize = 256 * 1024;
fn default_viewer_image_max_pixels() -> u64 {
    MAX_IMAGE_PIXELS
}

/// JSON request payload for `OP_DECODE_PAGE_IMAGE_FILE` (op 53).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DecodePageImageRequest {
    pub page_number: u32,
    pub resource: String,
    #[serde(default = "default_viewer_image_max_pixels")]
    pub max_pixels: u64,
}

/// Trailing JSON report returned by `OP_DECODE_PAGE_IMAGE_FILE` (op 53).
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(crate) enum DecodePageImageReport {
    Decoded {
        format: &'static str,
        width: u32,
        height: u32,
        #[serde(rename = "byteLength")]
        byte_length: u64,
        #[serde(rename = "isMask")]
        is_mask: bool,
        #[serde(rename = "hasAlpha")]
        has_alpha: bool,
        interpolate: bool,
        compatibility: SampleCompatibility,
    },
    Unsupported {
        reason: &'static str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexedBaseSpace {
    DeviceGray,
    DeviceRGB,
}

impl IndexedBaseSpace {
    fn components(self) -> usize {
        match self {
            Self::DeviceGray => 1,
            Self::DeviceRGB => 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ImageColorKind {
    /// `/ImageMask true`: 1-bit stencil painted with the active PDF fill color.
    /// Decoded RGBA8 carries `[255, 255, 255, alpha]` (`alpha` in `{0, 255}`).
    Stencil { inverted: bool },
    /// `/DeviceGray` with `bits` in `{1, 2, 4, 8}`.
    DeviceGray { bits: u8, inverted: bool },
    /// `/DeviceRGB` with 8 bits per component.
    DeviceRGB,
    /// `[/Indexed base hival lookup]` with `bits` in `{1, 2, 4, 8}`.
    Indexed {
        base: IndexedBaseSpace,
        hival: u8,
        bits: u8,
    },
}

impl ImageColorKind {
    fn sample_components(&self) -> usize {
        match self {
            Self::Stencil { .. } | Self::DeviceGray { .. } | Self::Indexed { .. } => 1,
            Self::DeviceRGB => 3,
        }
    }

    fn bits_per_component(&self) -> u8 {
        match self {
            Self::Stencil { .. } => 1,
            Self::DeviceGray { bits, .. } | Self::Indexed { bits, .. } => *bits,
            Self::DeviceRGB => 8,
        }
    }

    fn is_mask(&self) -> bool {
        matches!(self, Self::Stencil { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SoftMaskSpec {
    bits: u8,
    inverted: bool,
}

#[derive(Clone, Copy, Debug)]
struct ValidatedSoftMask<'d> {
    object_id: Option<ObjectId>,
    stream: &'d Stream,
    spec: SoftMaskSpec,
}

#[derive(Clone, Debug)]
struct ValidatedImageSpec<'d> {
    object_id: Option<ObjectId>,
    stream: &'d Stream,
    width: u32,
    height: u32,
    color: ImageColorKind,
    indexed_palette: Option<Vec<u8>>,
    interpolate: bool,
    soft_mask: Option<ValidatedSoftMask<'d>>,
}

impl<'a> Resources<'a> {
    pub(crate) fn image<S: ByteSource>(
        &self,
        pdf: &'a crate::SourcePdf<S>,
        name: &[u8],
        matrix: [f64; 6],
    ) -> std::result::Result<DrawCommand, &'static str> {
        let resource = format!("{}{}", self.prefix, validate_resource_name(name)?);
        let spec = validate_page_image_resource(
            &pdf.document,
            &self.scope,
            name,
            MAX_IMAGE_PIXELS,
            &|id, s, limit| pdf.with_bytes(id, s, limit),
        )?;
        Ok(DrawCommand::Image {
            resource,
            width: spec.width,
            height: spec.height,
            matrix,
            mask: spec.color.is_mask(),
            interpolate: spec.interpolate,
        })
    }
}

pub(crate) fn parse_decode_page_image_request(
    request_json: &[u8],
) -> Result<DecodePageImageRequest> {
    let request: DecodePageImageRequest =
        crate::parse_json_sidecar_bytes(request_json, "decode page image request")?;
    if request.page_number == 0 {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "decodePageImageFile requires a 1-based pageNumber",
        ));
    }
    if request.resource.is_empty() || request.resource.len() > 4096 {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "decodePageImageFile requires a bounded resource path",
        ));
    }
    if request.max_pixels == 0 || request.max_pixels > MAX_IMAGE_PIXELS {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "decodePageImageFile maxPixels is out of bounds",
        ));
    }
    Ok(request)
}

pub(crate) fn decode_page_image_from_loaded<S: ByteSource>(
    pdf: &crate::SourcePdf<S>,
    page_id: ObjectId,
    resource_name: &[u8],
    max_pixels: u64,
    output: &mut impl Write,
) -> Result<DecodePageImageReport> {
    decode_page_image_from_doc(
        &pdf.document,
        page_id,
        resource_name,
        max_pixels,
        &|id, s, limit| pdf.with_bytes(id, s, limit),
        output,
    )
}

/// Op 53 addresses an image through its page, never an arbitrary object id.
pub(crate) fn decode_page_image<S: ByteSource>(
    source: S,
    len: u64,
    request_json: &[u8],
    output: &mut impl Write,
) -> Result<DecodePageImageReport> {
    let request = parse_decode_page_image_request(request_json)?;
    let cached_source = crate::RangeCacheSource::new(source);
    let (pdf, page_id) = crate::load_viewer_image_source(
        cached_source,
        len,
        request.page_number,
        request.resource.as_bytes(),
    )?;
    decode_page_image_from_loaded(
        &pdf,
        page_id,
        request.resource.as_bytes(),
        request.max_pixels,
        output,
    )
}

fn decode_page_image_from_doc<'d>(
    doc: &'d Document,
    page_id: ObjectId,
    resource_name: &[u8],
    max_pixels: u64,
    read_stream: &impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
    output: &mut impl Write,
) -> Result<DecodePageImageReport> {
    if catalog_has_non_device_output_intent(doc) {
        return Ok(DecodePageImageReport::Unsupported {
            reason: "document has non-device output intent",
        });
    }

    let (resources, resource_name) = match Resources::image_scope(doc, page_id, resource_name) {
        Ok(resources) => resources,
        Err(reason) => return Ok(DecodePageImageReport::Unsupported { reason }),
    };
    let spec = match validate_page_image_resource(
        doc,
        &resources.scope,
        resource_name,
        max_pixels,
        read_stream,
    ) {
        Ok(spec) => spec,
        Err(reason) => {
            if reason == "image exceeds pixel budget" {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "viewer image exceeds the requested pixel budget",
                ));
            }
            return Ok(DecodePageImageReport::Unsupported { reason });
        }
    };

    let indexed_palette = spec.indexed_palette;

    let mut compatibility = SampleCompatibility::Exact;
    let Some(base_samples) = image_samples_read(
        doc,
        spec.stream,
        spec.object_id,
        spec.color.sample_components(),
        spec.color.bits_per_component(),
        max_pixels,
        &mut compatibility,
        true,
        read_stream,
    )?
    else {
        return Ok(DecodePageImageReport::Unsupported {
            reason: "image stream codec or header is not supported",
        });
    };

    if base_samples.width != spec.width || base_samples.height != spec.height {
        return Ok(DecodePageImageReport::Unsupported {
            reason: "decoded image dimensions do not match dictionary",
        });
    }

    let soft_mask_samples = match spec.soft_mask {
        None => None,
        Some(ValidatedSoftMask {
            object_id: mask_id,
            stream: mask_stream,
            spec: mask_spec,
        }) => {
            let Some(mask_samples) = image_samples_read(
                doc,
                mask_stream,
                mask_id,
                1,
                mask_spec.bits,
                max_pixels,
                &mut compatibility,
                true,
                read_stream,
            )?
            else {
                return Ok(DecodePageImageReport::Unsupported {
                    reason: "soft mask stream codec or header is not supported",
                });
            };
            if mask_samples.width != spec.width || mask_samples.height != spec.height {
                return Ok(DecodePageImageReport::Unsupported {
                    reason: "soft mask decoded dimensions do not match base image",
                });
            }
            Some((mask_samples, mask_spec))
        }
    };

    let byte_length = u64::from(spec.width)
        .checked_mul(u64::from(spec.height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| domain_error(NativeErrorCode::TooLarge, "RGBA8 byte length overflow"))?;

    let mut writer = BufWriter::with_capacity(SINK_BUF_CAPACITY, output);
    stream_rgba8_rows(
        spec.width,
        spec.height,
        &spec.color,
        &base_samples,
        indexed_palette.as_deref(),
        soft_mask_samples
            .as_ref()
            .map(|(samples, mask_spec)| (samples, *mask_spec)),
        &mut writer,
    )?;
    writer.flush().map_err(io_domain_error)?;

    let is_mask = spec.color.is_mask();
    let has_alpha = is_mask || soft_mask_samples.is_some();

    Ok(DecodePageImageReport::Decoded {
        format: "rgba8",
        width: spec.width,
        height: spec.height,
        byte_length,
        is_mask,
        has_alpha,
        interpolate: spec.interpolate,
        compatibility,
    })
}

fn ext_gs_number(val: &Object) -> Option<f64> {
    let raw = match *val {
        Object::Integer(v) => v as f64,
        Object::Real(v) => crate::scan_cleanup_pdf::written_real(f64::from(v)),
        _ => return None,
    };
    if !raw.is_finite() {
        return None;
    }
    Some(if raw == 0.0 { 0.0 } else { raw })
}

/// Strictly validates and parses a supported `/ExtGState` dictionary for the
/// Canvas2D display list. Fails closed on unsupported or unknown keys (such as
/// `SMask` dictionaries, `AIS true`, overprint `OP`/`op true`, non-separable
/// blend modes, transfer functions, halftones, or `Font`).
pub(super) fn parse_ext_g_state(
    document: &Document,
    scope: &ResourceScope<'_>,
    name: &[u8],
) -> std::result::Result<crate::viewer_paths::ExtGStateUpdate, &'static str> {
    use crate::viewer_paths::{
        BlendMode, ExtGStateUpdate, LineCap, LineJoin, RenderingIntent, MAX_DASH_ARRAY_LEN,
    };

    let Some(&raw_gs) = scope.ext_g_states.get(name) else {
        return Err("ExtGState not found in page resources");
    };
    let Some(dict) = resolved_dictionary(document, raw_gs) else {
        return Err("ExtGState is not a dictionary");
    };
    let mut update = ExtGStateUpdate::default();
    for (key, raw_val) in dict {
        let Ok(val) = document.resolved(raw_val) else {
            return Err("unresolved ExtGState entry");
        };
        let ok = match key.as_slice() {
            b"Type" => {
                matches!(val, Object::Null) || val.as_name().ok() == Some(b"ExtGState".as_slice())
            }
            b"LW" => match val {
                Object::Null => true,
                _ => match ext_gs_number(val) {
                    Some(w) if w >= 0.0 => {
                        update.line_width = Some(w);
                        true
                    }
                    _ => false,
                },
            },
            b"LC" => match val {
                Object::Null => true,
                Object::Integer(0) => {
                    update.line_cap = Some(LineCap::Butt);
                    true
                }
                Object::Integer(1) => {
                    update.line_cap = Some(LineCap::Round);
                    true
                }
                Object::Integer(2) => {
                    update.line_cap = Some(LineCap::Square);
                    true
                }
                _ => false,
            },
            b"LJ" => match val {
                Object::Null => true,
                Object::Integer(0) => {
                    update.line_join = Some(LineJoin::Miter);
                    true
                }
                Object::Integer(1) => {
                    update.line_join = Some(LineJoin::Round);
                    true
                }
                Object::Integer(2) => {
                    update.line_join = Some(LineJoin::Bevel);
                    true
                }
                _ => false,
            },
            b"ML" => match val {
                Object::Null => true,
                _ => match ext_gs_number(val) {
                    Some(limit) if limit > 0.0 => {
                        update.miter_limit = Some(limit);
                        true
                    }
                    _ => false,
                },
            },
            b"D" => match val {
                Object::Null => true,
                Object::Array(pair) if pair.len() == 2 => {
                    let Ok(Object::Array(raw_pattern)) = document.resolved(&pair[0]) else {
                        return Err("invalid ExtGState dash pattern");
                    };
                    let Ok(phase_obj) = document.resolved(&pair[1]) else {
                        return Err("unresolved ExtGState dash phase");
                    };
                    let Some(phase) = ext_gs_number(phase_obj) else {
                        return Err("invalid ExtGState dash phase");
                    };
                    if raw_pattern.is_empty() {
                        update.dash = Some((Vec::new(), 0.0));
                        true
                    } else if raw_pattern.len() > MAX_DASH_ARRAY_LEN {
                        return Err("ExtGState dash array length limit exceeded");
                    } else {
                        let mut array = Vec::with_capacity(raw_pattern.len());
                        let mut any_positive = false;
                        for item in raw_pattern {
                            let Ok(resolved_item) = document.resolved(item) else {
                                return Err("unresolved ExtGState dash element");
                            };
                            let Some(len) = ext_gs_number(resolved_item) else {
                                return Err("invalid ExtGState dash element");
                            };
                            if len < 0.0 {
                                return Err("negative ExtGState dash length");
                            }
                            if len > 0.0 {
                                any_positive = true;
                            }
                            array.push(len);
                        }
                        if !any_positive {
                            return Err("all-zero ExtGState dash array");
                        }
                        update.dash = Some((array, phase));
                        true
                    }
                }
                _ => false,
            },
            b"RI" => match val {
                Object::Null => true,
                Object::Name(intent) => match RenderingIntent::from_pdf_name(intent) {
                    Ok(ri) => {
                        update.rendering_intent = Some(ri);
                        true
                    }
                    Err(_) => false,
                },
                _ => false,
            },
            b"FL" => match val {
                Object::Null => true,
                _ => match ext_gs_number(val) {
                    Some(fl) if (0.0..=100.0).contains(&fl) => {
                        update.flatness = Some(fl);
                        true
                    }
                    _ => false,
                },
            },
            b"CA" => match val {
                Object::Null => true,
                _ => match ext_gs_number(val) {
                    Some(alpha) if (0.0..=1.0).contains(&alpha) => {
                        update.stroke_alpha = Some(alpha);
                        true
                    }
                    _ => false,
                },
            },
            b"ca" => match val {
                Object::Null => true,
                _ => match ext_gs_number(val) {
                    Some(alpha) if (0.0..=1.0).contains(&alpha) => {
                        update.fill_alpha = Some(alpha);
                        true
                    }
                    _ => false,
                },
            },
            b"BM" => match val {
                Object::Null => true,
                Object::Name(mode) => match BlendMode::from_pdf_name(mode) {
                    Ok(bm) => {
                        update.blend_mode = Some(bm);
                        true
                    }
                    Err(_) => false,
                },
                Object::Array(items) if !items.is_empty() && items.len() <= 32 => {
                    let first = document
                        .resolved(&items[0])
                        .ok()
                        .and_then(|o| o.as_name().ok())
                        .and_then(|n| BlendMode::from_pdf_name(n).ok());
                    if let Some(bm) = first {
                        update.blend_mode = Some(bm);
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            },
            b"SMask" => {
                matches!(val, Object::Null) || val.as_name().ok() == Some(b"None".as_slice())
            }
            b"TR" => {
                matches!(val, Object::Null) || val.as_name().ok() == Some(b"Identity".as_slice())
            }
            b"TR2" => {
                matches!(val, Object::Null)
                    || val
                        .as_name()
                        .ok()
                        .is_some_and(|n| matches!(n, b"Identity" | b"Default"))
            }
            b"BG" | b"UCR" => matches!(val, Object::Null),
            b"BG2" | b"UCR2" | b"HT" => {
                matches!(val, Object::Null) || val.as_name().ok() == Some(b"Default".as_slice())
            }
            b"OP" | b"op" | b"AIS" => matches!(val, Object::Null | Object::Boolean(false)),
            b"OPM" => matches!(val, Object::Null | Object::Integer(0 | 1)),
            b"SA" | b"TK" => matches!(val, Object::Null | Object::Boolean(_)),
            b"SM" => match val {
                Object::Null => true,
                _ => ext_gs_number(val).is_some_and(|sm| (0.0..=1.0).contains(&sm)),
            },
            _ => false,
        };
        if !ok {
            return Err("unsupported ExtGState parameter");
        }
    }
    Ok(update)
}

/// Shared metadata-only validation of a page `/XObject` image resource.
/// Called by both display-list compilation and bounded image decoding so the
/// admission boundary cannot drift.
fn validate_page_image_resource<'d>(
    document: &'d Document,
    scope: &ResourceScope<'d>,
    name: &[u8],
    max_pixels: u64,
    read_stream: &impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
) -> std::result::Result<ValidatedImageSpec<'d>, &'static str> {
    let Some(&object) = scope.xobjects.get(name) else {
        return Err("XObject is not in the page resources");
    };
    let Some((object_id, stream)) = resolve_stream_with_id(document, object) else {
        return Err("XObject is not a stream");
    };
    let dict = &stream.dict;
    let subtype = dict
        .get(b"Subtype")
        .ok()
        .and_then(|raw| document.resolved(raw).ok())
        .and_then(|obj| obj.as_name().ok());
    if subtype != Some(b"Image".as_slice()) {
        return Err("XObject is not an Image");
    }
    validate_image_dictionary_guards(document, dict)?;

    let Some((width, height)) = image_dimensions(document, dict) else {
        return Err("image has no valid dimensions");
    };
    if width > MAX_VIEWER_IMAGE_DIMENSION || height > MAX_VIEWER_IMAGE_DIMENSION {
        return Err("image dimension exceeds limit");
    }
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err("image exceeds pixel budget");
    }

    let (stencil, raw_bits) = image_bits(document, dict, 8);
    let is_jpx = has_terminal_jpx_filter(document, dict);
    let bits = if is_jpx && !stencil { 8 } else { raw_bits };

    if stencil {
        if raw_bits != 1 {
            return Err("stencil image must have BitsPerComponent 1");
        }
        if has_non_null_entry(document, dict, b"SMask") {
            return Err("stencil image cannot carry an SMask");
        }
        let Some(inverted) = decode_polarity(document, dict, 1) else {
            return Err("stencil Decode is not default or inverted");
        };
        validate_stream_filter_chain(document, dict, width, height, 1, 1, false)?;
        return Ok(ValidatedImageSpec {
            object_id,
            stream,
            width,
            height,
            color: ImageColorKind::Stencil { inverted },
            indexed_palette: None,
            interpolate: interpolate(dict),
            soft_mask: None,
        });
    }

    let (color, indexed_palette) =
        validate_image_color_space_and_decode(document, scope, dict, bits, is_jpx, read_stream)?;

    let is_indexed = matches!(color, ImageColorKind::Indexed { .. });
    validate_stream_filter_chain(
        document,
        dict,
        width,
        height,
        color.sample_components(),
        color.bits_per_component(),
        is_indexed,
    )?;

    let soft_mask = validate_soft_mask(document, dict, width, height)?;

    Ok(ValidatedImageSpec {
        object_id,
        stream,
        width,
        height,
        color,
        indexed_palette,
        interpolate: interpolate(dict),
        soft_mask,
    })
}

pub(super) fn has_non_null_entry(document: &Document, dict: &Dictionary, key: &[u8]) -> bool {
    let Ok(raw) = dict.get(key) else {
        return false;
    };
    match document.resolved(raw) {
        Ok(Object::Null) => false,
        Ok(Object::Name(name)) if key == b"SMask" && name == b"None" => false,
        _ => true,
    }
}

fn validate_image_dictionary_guards(
    document: &Document,
    dict: &Dictionary,
) -> std::result::Result<(), &'static str> {
    if has_non_null_entry(document, dict, b"OC") {
        return Err("image uses optional content");
    }
    if has_non_null_entry(document, dict, b"Mask") {
        return Err("image has an explicit or color-key mask");
    }
    if has_non_null_entry(document, dict, b"Alternates") {
        return Err("image carries Alternates");
    }
    if has_non_null_entry(document, dict, b"OPI") {
        return Err("image carries OPI");
    }
    if has_embedded_opacity(document, dict) {
        return Err("image has embedded opacity");
    }
    Ok(())
}

fn has_terminal_jpx_filter(document: &Document, dict: &Dictionary) -> bool {
    image_filters(document, dict).is_some_and(|filters| {
        let transport_count = filters
            .iter()
            .take_while(|name| canonical_transport_filter(name).is_some())
            .count();
        transport_count <= MAX_TRANSPORT_FILTER_STAGES
            && matches!(filters[transport_count..], [b"JPXDecode"])
    })
}

fn resolve_color_space_object<'d>(
    document: &'d Document,
    scope: &ResourceScope<'d>,
    raw: &'d Object,
    depth: u8,
) -> std::result::Result<&'d Object, &'static str> {
    if depth > 2 {
        return Err("nested color space indirection");
    }
    let resolved = document
        .resolved(raw)
        .map_err(|_| "unresolved image ColorSpace")?;
    if let Object::Name(name) = resolved {
        if let Some(&named_cs) = scope.color_spaces.get(name.as_slice()) {
            // Avoid infinite recursion if /DeviceGray maps to itself.
            if !matches!(
                name.as_slice(),
                b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK"
            ) {
                return resolve_color_space_object(document, scope, named_cs, depth + 1);
            }
        }
    }
    Ok(resolved)
}

fn resolve_device_space_name(
    document: &Document,
    scope: &ResourceScope<'_>,
    raw: &Object,
    depth: u8,
) -> std::result::Result<IndexedBaseSpace, &'static str> {
    let cs = resolve_color_space_object(document, scope, raw, depth)?;
    let name = match cs {
        Object::Name(name) => Some(name.as_slice()),
        Object::Array(values) if values.len() == 1 => document
            .resolved(&values[0])
            .ok()
            .and_then(|o| o.as_name().ok()),
        _ => None,
    };
    match name {
        Some(b"DeviceGray" | b"G") => {
            if has_default_color_space(document, scope, b"DefaultGray", b"DeviceGray") {
                return Err("page remaps DeviceGray with DefaultGray");
            }
            Ok(IndexedBaseSpace::DeviceGray)
        }
        Some(b"DeviceRGB" | b"RGB") => {
            if has_default_color_space(document, scope, b"DefaultRGB", b"DeviceRGB") {
                return Err("page remaps DeviceRGB with DefaultRGB");
            }
            Ok(IndexedBaseSpace::DeviceRGB)
        }
        _ => Err("image color space is not DeviceGray or DeviceRGB"),
    }
}

fn validate_image_color_space_and_decode<'d>(
    document: &'d Document,
    scope: &ResourceScope<'d>,
    dict: &'d Dictionary,
    bits_i64: i64,
    is_jpx: bool,
    read_stream: &impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
) -> std::result::Result<(ImageColorKind, Option<Vec<u8>>), &'static str> {
    let Some(raw_cs) = dict
        .get(b"ColorSpace")
        .ok()
        .or_else(|| dict.get(b"CS").ok())
    else {
        return Err("image is missing ColorSpace");
    };
    let cs = resolve_color_space_object(document, scope, raw_cs, 0)?;

    // Check for [/Indexed base hival lookup]
    if let Object::Array(values) = cs {
        if values.len() == 4
            && document
                .resolved(&values[0])
                .ok()
                .and_then(|o| o.as_name().ok())
                .is_some_and(|n| matches!(n, b"Indexed" | b"I"))
        {
            if is_jpx {
                return Err("JPXDecode with Indexed ColorSpace is not supported");
            }
            let base = resolve_device_space_name(document, scope, &values[1], 1)?;
            let hival = document
                .resolved(&values[2])
                .ok()
                .and_then(|o| o.as_i64().ok())
                .and_then(|v| u8::try_from(v).ok())
                .ok_or("Indexed ColorSpace hival out of range")?;
            let bits = match bits_i64 {
                1 | 2 | 4 | 8 => bits_i64 as u8,
                _ => return Err("Indexed image bit depth is not supported"),
            };
            validate_indexed_decode(document, dict, bits)?;
            // Verify lookup table is readable and large enough right now so
            // display-list admission fails closed on malformed lookup tables,
            // and keep the decoded palette so op 53 never re-reads the stream.
            let palette = read_indexed_palette(document, &values[3], base, hival, read_stream)
                .map_err(|_| "Indexed ColorSpace lookup stream could not be read")??;
            return Ok((ImageColorKind::Indexed { base, hival, bits }, Some(palette)));
        }
    }

    let base = resolve_device_space_name(document, scope, raw_cs, 0)?;
    match base {
        IndexedBaseSpace::DeviceGray => {
            let bits = match bits_i64 {
                1 | 2 | 4 | 8 => bits_i64 as u8,
                _ => return Err("DeviceGray image bit depth is not supported"),
            };
            let Some(inverted) = decode_polarity(document, dict, 1) else {
                return Err("DeviceGray image Decode is not supported");
            };
            Ok((ImageColorKind::DeviceGray { bits, inverted }, None))
        }
        IndexedBaseSpace::DeviceRGB => {
            if bits_i64 != 8 {
                return Err("DeviceRGB image bit depth is not supported");
            }
            let Some(inverted) = decode_polarity(document, dict, 3) else {
                return Err("DeviceRGB image Decode is not supported");
            };
            if inverted {
                return Err("DeviceRGB image Decode is not identity");
            }
            Ok((ImageColorKind::DeviceRGB, None))
        }
    }
}

fn validate_indexed_decode(
    document: &Document,
    dict: &Dictionary,
    bits: u8,
) -> std::result::Result<(), &'static str> {
    let Some(decode) = dictionary_value(document, dict, &[b"Decode", b"D"]) else {
        return Ok(());
    };
    let values = decode
        .as_array()
        .ok()
        .and_then(|arr| arr.iter().map(object_number).collect::<Option<Vec<_>>>())
        .ok_or("Indexed image Decode is unreadable")?;
    let max_index = f64::from((1u16 << bits) - 1);
    if values == [0.0, max_index] {
        Ok(())
    } else {
        Err("Indexed image Decode is not default")
    }
}

fn read_indexed_palette<'d>(
    document: &'d Document,
    lookup_obj: &'d Object,
    base: IndexedBaseSpace,
    hival: u8,
    read_stream: &impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
) -> Result<std::result::Result<Vec<u8>, &'static str>> {
    let required_bytes = (usize::from(hival) + 1) * base.components();
    let raw_bytes: Vec<u8> = match document.resolved(lookup_obj) {
        Ok(Object::String(bytes, _)) => bytes.clone(),
        Ok(Object::Stream(_)) => {
            let Some((stream_id, stream)) = resolve_stream_with_id(document, lookup_obj) else {
                return Ok(Err("Indexed lookup stream could not be resolved"));
            };
            let Some(filters) = image_filters(document, &stream.dict) else {
                return Ok(Err("Indexed lookup stream has unreadable filters"));
            };
            if filters.len() > MAX_TRANSPORT_FILTER_STAGES
                || filters
                    .iter()
                    .any(|f| canonical_transport_filter(f).is_none())
            {
                return Ok(Err("Indexed lookup stream uses unsupported filter"));
            }
            let Some(stage_params) =
                extract_stage_decode_parms(document, &stream.dict, filters.len())
            else {
                return Ok(Err("Indexed lookup stream has invalid DecodeParms"));
            };
            let loaded = match stream_id {
                Some(id) => match read_stream(id, stream, MAX_INDEXED_LOOKUP_BYTES) {
                    Ok(s) => s,
                    Err(_) => {
                        return Ok(Err("Indexed lookup stream exceeds budget or is unreadable"))
                    }
                },
                None => Cow::Borrowed(stream),
            };
            let decoded = decode_transport_stages(
                document,
                loaded.content.as_slice(),
                &filters,
                &stage_params,
            )?;
            decoded.into_owned()
        }
        _ => return Ok(Err("Indexed ColorSpace lookup is not a string or stream")),
    };
    if raw_bytes.len() < required_bytes {
        return Ok(Err("Indexed ColorSpace lookup table is shorter than hival"));
    }
    // Normalize palette to RGB triples (3 bytes per index entry).
    let mut rgb_palette = Vec::with_capacity((usize::from(hival) + 1) * 3);
    match base {
        IndexedBaseSpace::DeviceGray => {
            for &g in &raw_bytes[..required_bytes] {
                rgb_palette.extend_from_slice(&[g, g, g]);
            }
        }
        IndexedBaseSpace::DeviceRGB => {
            rgb_palette.extend_from_slice(&raw_bytes[..required_bytes]);
        }
    }
    Ok(Ok(rgb_palette))
}

fn validate_soft_mask<'d>(
    document: &'d Document,
    dict: &'d Dictionary,
    expected_width: u32,
    expected_height: u32,
) -> std::result::Result<Option<ValidatedSoftMask<'d>>, &'static str> {
    let Ok(raw_smask) = dict.get(b"SMask") else {
        return Ok(None);
    };
    match document.resolved(raw_smask) {
        Ok(Object::Null) => return Ok(None),
        Ok(Object::Name(name)) if name == b"None" => return Ok(None),
        Err(_) => return Err("unresolved image SMask"),
        Ok(_) => {}
    }
    let Some((mask_id, mask)) = resolve_stream_with_id(document, raw_smask) else {
        return Err("image SMask is not a stream");
    };
    let mask_dict = &mask.dict;
    let mask_subtype = mask_dict
        .get(b"Subtype")
        .ok()
        .and_then(|raw| document.resolved(raw).ok())
        .and_then(|obj| obj.as_name().ok());
    if mask_subtype != Some(b"Image".as_slice()) {
        return Err("image SMask is not an Image XObject");
    }
    if has_non_null_entry(document, mask_dict, b"Matte") {
        return Err("image SMask with Matte is not supported");
    }
    if has_non_null_entry(document, mask_dict, b"SMask") {
        return Err("nested image SMask is not supported");
    }
    validate_image_dictionary_guards(document, mask_dict)?;
    let (mask_is_stencil, raw_mask_bits) = image_bits(document, mask_dict, 8);
    if mask_is_stencil {
        return Err("image SMask cannot be an ImageMask");
    }
    let mask_jpx = has_terminal_jpx_filter(document, mask_dict);
    let mask_bits_i64 = if mask_jpx { 8 } else { raw_mask_bits };
    let mask_bits = match mask_bits_i64 {
        1 | 8 => mask_bits_i64 as u8,
        _ => return Err("image SMask bit depth must be 1 or 8"),
    };
    if let Ok(raw_cs) = mask_dict.get(b"ColorSpace") {
        let cs = document
            .resolved(raw_cs)
            .map_err(|_| "unresolved SMask ColorSpace")?;
        let is_gray = match cs {
            Object::Name(name) => name == b"DeviceGray",
            Object::Array(items) if items.len() == 1 => {
                document
                    .resolved(&items[0])
                    .ok()
                    .and_then(|o| o.as_name().ok())
                    == Some(b"DeviceGray".as_slice())
            }
            _ => false,
        };
        if !is_gray {
            return Err("image SMask ColorSpace must be DeviceGray");
        }
    }
    let Some((mw, mh)) = image_dimensions(document, mask_dict) else {
        return Err("image SMask has no valid dimensions");
    };
    if (mw, mh) != (expected_width, expected_height) {
        return Err("image SMask dimensions differ from base image");
    }
    let Some(inverted) = decode_polarity(document, mask_dict, 1) else {
        return Err("image SMask Decode is not supported");
    };
    validate_stream_filter_chain(document, mask_dict, mw, mh, 1, mask_bits, false)?;
    Ok(Some(ValidatedSoftMask {
        object_id: mask_id,
        stream: mask,
        spec: SoftMaskSpec {
            bits: mask_bits,
            inverted,
        },
    }))
}

fn extract_stage_decode_parms<'d>(
    document: &'d Document,
    dict: &'d Dictionary,
    filter_count: usize,
) -> Option<Vec<Option<&'d Dictionary>>> {
    let raw_decode_parms = dict
        .get(b"DecodeParms")
        .ok()
        .or_else(|| dict.get(b"DP").ok());
    match raw_decode_parms {
        None => Some(vec![None; filter_count]),
        Some(raw) => match document.resolved(raw) {
            Err(_) => None,
            Ok(Object::Null) => Some(vec![None; filter_count]),
            Ok(Object::Dictionary(d)) if filter_count == 1 => Some(vec![Some(d)]),
            Ok(Object::Array(values)) if values.len() == filter_count => {
                let mut parsed = Vec::with_capacity(values.len());
                for value in values {
                    match document.resolved(value) {
                        Ok(Object::Dictionary(d)) => parsed.push(Some(d)),
                        Ok(Object::Null) => parsed.push(None),
                        Ok(_) | Err(_) => return None,
                    }
                }
                Some(parsed)
            }
            Ok(_) => None,
        },
    }
}

/// Validates filter chain and codec parameters strictly against what
/// `scan_cleanup_pdf::image_samples_read` decodes, without reading the stream
/// bytes.
fn validate_stream_filter_chain(
    document: &Document,
    dict: &Dictionary,
    width: u32,
    height: u32,
    components: usize,
    bits: u8,
    is_indexed: bool,
) -> std::result::Result<(), &'static str> {
    let Some(filters) = image_filters(document, dict) else {
        return Err("image has unreadable Filter");
    };
    let Some(stage_params) = extract_stage_decode_parms(document, dict, filters.len()) else {
        return Err("image has invalid DecodeParms");
    };
    let transport_count = filters
        .iter()
        .take_while(|name| canonical_transport_filter(name).is_some())
        .count();
    if transport_count > MAX_TRANSPORT_FILTER_STAGES {
        return Err("image exceeds transport filter chain depth");
    }
    // Validate that transport stage DecodeParms dictionaries are resolvable.
    for parms in stage_params[..transport_count].iter().flatten() {
        for (_, value) in *parms {
            if document.resolved(value).is_err() {
                return Err("unresolved DecodeParms entry in transport filter");
            }
        }
    }
    let codec_filters = &filters[transport_count..];
    let codec_params = stage_params.get(transport_count).copied().flatten();
    let parameter = |key: &[u8]| -> Option<std::result::Result<&Object, ()>> {
        let raw = codec_params?.get(key).ok()?;
        Some(document.resolved(raw).map_err(|_| ()))
    };

    match codec_filters {
        [] => Ok(()),
        [b"CCITTFaxDecode" | b"CCF"] => {
            if bits != 1 || components != 1 {
                return Err("CCITTFaxDecode requires 1-bit single-component samples");
            }
            let k = match parameter(b"K") {
                None => 0,
                Some(Ok(o)) => o.as_i64().map_err(|_| "invalid CCITT K")?,
                Some(Err(())) => return Err("unresolved CCITT K"),
            };
            let columns = match parameter(b"Columns") {
                None => 1728,
                Some(Ok(o)) => o.as_i64().map_err(|_| "invalid CCITT Columns")?,
                Some(Err(())) => return Err("unresolved CCITT Columns"),
            };
            let rows = match parameter(b"Rows") {
                None | Some(Ok(Object::Null)) => 0,
                Some(Ok(o)) => o.as_i64().map_err(|_| "invalid CCITT Rows")?,
                Some(Err(())) => return Err("unresolved CCITT Rows"),
            };
            let effective_rows = if rows == 0 { i64::from(height) } else { rows };
            let _black_is_1 = match parameter(b"BlackIs1") {
                None => false,
                Some(Ok(o)) => o.as_bool().map_err(|_| "invalid CCITT BlackIs1")?,
                Some(Err(())) => return Err("unresolved CCITT BlackIs1"),
            };
            let aligned = match parameter(b"EncodedByteAlign") {
                None => false,
                Some(Ok(o)) => o.as_bool().map_err(|_| "invalid CCITT EncodedByteAlign")?,
                Some(Err(())) => return Err("unresolved CCITT EncodedByteAlign"),
            };
            if k >= 0
                || aligned
                || columns != i64::from(width)
                || effective_rows != i64::from(height)
            {
                return Err("CCITTFaxDecode parameters are outside supported Group 4 subset");
            }
            Ok(())
        }
        [b"JBIG2Decode"] => {
            if bits != 1 || components != 1 {
                return Err("JBIG2Decode requires 1-bit single-component samples");
            }
            let has_globals = codec_params.is_some_and(|parameters| {
                dict_has_or_unresolved_jbig2_globals(document, parameters)
            });
            if has_globals {
                return Err("JBIG2Decode with JBIG2Globals is not supported");
            }
            Ok(())
        }
        [b"DCTDecode" | b"DCT"] => {
            if is_indexed || bits != 8 || !matches!(components, 1 | 3) {
                return Err("DCTDecode requires 8-bit DeviceGray or DeviceRGB");
            }
            match parameter(b"ColorTransform") {
                None | Some(Ok(Object::Null)) => Ok(()),
                Some(Ok(o)) => {
                    o.as_i64().map_err(|_| "invalid DCT ColorTransform")?;
                    Ok(())
                }
                Some(Err(())) => Err("unresolved DCT ColorTransform"),
            }
        }
        [b"JPXDecode"] => {
            if is_indexed || bits != 8 || !matches!(components, 1 | 3) {
                return Err("JPXDecode requires 8-bit DeviceGray or DeviceRGB");
            }
            Ok(())
        }
        _ => Err("unsupported image filter chain"),
    }
}

/// Streams top-down straight-alpha RGBA8888 pixels row-by-row into `writer`.
fn stream_rgba8_rows(
    width: u32,
    height: u32,
    color: &ImageColorKind,
    base: &DecodedSamples,
    indexed_palette: Option<&[u8]>,
    soft_mask: Option<(&DecodedSamples, SoftMaskSpec)>,
    writer: &mut impl Write,
) -> Result<()> {
    let w = width as usize;
    let h = height as usize;
    let row_rgba_bytes = w
        .checked_mul(4)
        .ok_or_else(|| domain_error(NativeErrorCode::TooLarge, "RGBA8 row byte length overflow"))?;
    let mut row_buf = vec![0u8; row_rgba_bytes];

    let base_stride = w
        .checked_mul(color.sample_components())
        .and_then(|v| v.checked_mul(usize::from(color.bits_per_component())))
        .map(|v| v.div_ceil(8))
        .ok_or("image row stride overflow")?;
    let mask_stride =
        soft_mask.map(|(_, mask_spec)| w.saturating_mul(usize::from(mask_spec.bits)).div_ceil(8));

    if base.data.len() < base_stride.saturating_mul(h) {
        return Err("decoded base image buffer is shorter than expected".into());
    }
    if let (Some((mask_samples, mask_spec)), Some(stride)) = (soft_mask, mask_stride) {
        if !matches!(mask_spec.bits, 1 | 8) {
            return Err("unsupported SMask bit depth".into());
        }
        if mask_samples.data.len() < stride.saturating_mul(h) {
            return Err("decoded soft mask buffer is shorter than expected".into());
        }
    }

    // Hoist lookup tables once outside the row loop.
    const IDENTITY_U8_LUT: [u8; 256] = {
        let mut lut = [0u8; 256];
        let mut i = 0;
        while i < 256 {
            lut[i] = i as u8;
            i += 1;
        }
        lut
    };
    const INVERTED_U8_LUT: [u8; 256] = {
        let mut lut = [0u8; 256];
        let mut i = 0;
        while i < 256 {
            lut[i] = 255 - i as u8;
            i += 1;
        }
        lut
    };

    enum RowPlan {
        Stencil { alpha_lut: [u8; 2] },
        Gray1 { lut: [u8; 2] },
        Gray2 { lut: [u8; 4] },
        Gray4 { lut: [u8; 16] },
        Gray8 { lut: &'static [u8; 256] },
        Rgb,
        Indexed { bits: u8, lut: Box<[[u8; 3]; 256]> },
    }

    let plan = match *color {
        ImageColorKind::Stencil { inverted } => {
            // PDF 1.7 §8.9.6.2: sample 0 paints by default; Decode [1 0] flips it.
            RowPlan::Stencil {
                alpha_lut: if inverted { [0, 255] } else { [255, 0] },
            }
        }
        ImageColorKind::DeviceGray { bits, inverted } => match bits {
            1 => RowPlan::Gray1 {
                lut: if inverted { [255, 0] } else { [0, 255] },
            },
            2 => RowPlan::Gray2 {
                lut: std::array::from_fn(|i| {
                    let v = (i as u8) * 85;
                    if inverted {
                        255 - v
                    } else {
                        v
                    }
                }),
            },
            4 => RowPlan::Gray4 {
                lut: std::array::from_fn(|i| {
                    let v = (i as u8) * 17;
                    if inverted {
                        255 - v
                    } else {
                        v
                    }
                }),
            },
            8 => RowPlan::Gray8 {
                lut: if inverted {
                    &INVERTED_U8_LUT
                } else {
                    &IDENTITY_U8_LUT
                },
            },
            _ => return Err("unsupported DeviceGray bit depth".into()),
        },
        ImageColorKind::DeviceRGB => RowPlan::Rgb,
        ImageColorKind::Indexed { hival, bits, .. } => {
            if !matches!(bits, 1 | 2 | 4 | 8) {
                return Err("unsupported Indexed bit depth".into());
            }
            let palette = indexed_palette.ok_or("missing Indexed palette")?;
            let max_idx = usize::from(hival);
            if palette.len() < (max_idx + 1) * 3 {
                return Err("Indexed palette is shorter than hival".into());
            }
            let lut = Box::new(std::array::from_fn(|code| {
                let idx = code.min(max_idx) * 3;
                [palette[idx], palette[idx + 1], palette[idx + 2]]
            }));
            RowPlan::Indexed { bits, lut }
        }
    };

    #[derive(Clone, Copy)]
    enum MaskPlan<'a> {
        Opaque,
        Bits1 {
            data: &'a [u8],
            stride: usize,
            lut: [u8; 2],
        },
        Bits8 {
            data: &'a [u8],
            stride: usize,
            lut: &'static [u8; 256],
        },
    }

    let mask_plan = match (soft_mask, mask_stride) {
        (Some((mask_samples, mask_spec)), Some(stride)) => match mask_spec.bits {
            1 => MaskPlan::Bits1 {
                data: &mask_samples.data,
                stride,
                lut: if mask_spec.inverted {
                    [255, 0]
                } else {
                    [0, 255]
                },
            },
            8 => MaskPlan::Bits8 {
                data: &mask_samples.data,
                stride,
                lut: if mask_spec.inverted {
                    &INVERTED_U8_LUT
                } else {
                    &IDENTITY_U8_LUT
                },
            },
            _ => return Err("unsupported SMask bit depth".into()),
        },
        _ => MaskPlan::Opaque,
    };

    #[inline(always)]
    fn mask_alpha(mask_plan: &MaskPlan<'_>, y: usize, x: usize) -> u8 {
        match *mask_plan {
            MaskPlan::Opaque => 255,
            MaskPlan::Bits1 { data, stride, lut } => {
                let bit = usize::from((data[y * stride + (x >> 3)] >> (7 - (x & 7))) & 1);
                lut[bit]
            }
            MaskPlan::Bits8 { data, stride, lut } => lut[usize::from(data[y * stride + x])],
        }
    }

    for y in 0..h {
        let base_row = &base.data[y * base_stride..(y + 1) * base_stride];
        match (&plan, &mask_plan) {
            (RowPlan::Stencil { alpha_lut }, MaskPlan::Opaque) => {
                for (x, px) in row_buf.chunks_exact_mut(4).enumerate() {
                    let bit = usize::from((base_row[x >> 3] >> (7 - (x & 7))) & 1);
                    px[0] = 255;
                    px[1] = 255;
                    px[2] = 255;
                    px[3] = alpha_lut[bit];
                }
            }
            (RowPlan::Stencil { .. }, mask) => {
                for (x, px) in row_buf.chunks_exact_mut(4).enumerate() {
                    px[0] = 255;
                    px[1] = 255;
                    px[2] = 255;
                    px[3] = mask_alpha(mask, y, x);
                }
            }
            (RowPlan::Gray1 { lut }, MaskPlan::Opaque) => {
                for (x, px) in row_buf.chunks_exact_mut(4).enumerate() {
                    let g = lut[usize::from((base_row[x >> 3] >> (7 - (x & 7))) & 1)];
                    px[0] = g;
                    px[1] = g;
                    px[2] = g;
                    px[3] = 255;
                }
            }
            (RowPlan::Gray1 { lut }, mask) => {
                for (x, px) in row_buf.chunks_exact_mut(4).enumerate() {
                    let g = lut[usize::from((base_row[x >> 3] >> (7 - (x & 7))) & 1)];
                    px[0] = g;
                    px[1] = g;
                    px[2] = g;
                    px[3] = mask_alpha(mask, y, x);
                }
            }
            (RowPlan::Gray2 { lut }, mask) => {
                for (x, px) in row_buf.chunks_exact_mut(4).enumerate() {
                    let code = usize::from((base_row[x >> 2] >> (6 - ((x & 3) << 1))) & 0x03);
                    let g = lut[code];
                    px[0] = g;
                    px[1] = g;
                    px[2] = g;
                    px[3] = mask_alpha(mask, y, x);
                }
            }
            (RowPlan::Gray4 { lut }, mask) => {
                for (x, px) in row_buf.chunks_exact_mut(4).enumerate() {
                    let code = usize::from((base_row[x >> 1] >> (4 - ((x & 1) << 2))) & 0x0F);
                    let g = lut[code];
                    px[0] = g;
                    px[1] = g;
                    px[2] = g;
                    px[3] = mask_alpha(mask, y, x);
                }
            }
            (RowPlan::Gray8 { lut }, MaskPlan::Opaque) => {
                for (&raw, px) in base_row.iter().zip(row_buf.chunks_exact_mut(4)) {
                    let g = lut[usize::from(raw)];
                    px[0] = g;
                    px[1] = g;
                    px[2] = g;
                    px[3] = 255;
                }
            }
            (
                RowPlan::Gray8 { lut },
                MaskPlan::Bits8 {
                    data,
                    stride,
                    lut: m_lut,
                },
            ) => {
                let mask_row = &data[y * *stride..(y + 1) * *stride];
                for ((&raw, &m_raw), px) in base_row
                    .iter()
                    .zip(mask_row.iter())
                    .zip(row_buf.chunks_exact_mut(4))
                {
                    let g = lut[usize::from(raw)];
                    px[0] = g;
                    px[1] = g;
                    px[2] = g;
                    px[3] = m_lut[usize::from(m_raw)];
                }
            }
            (RowPlan::Gray8 { lut }, mask) => {
                for (x, (&raw, px)) in base_row.iter().zip(row_buf.chunks_exact_mut(4)).enumerate()
                {
                    let g = lut[usize::from(raw)];
                    px[0] = g;
                    px[1] = g;
                    px[2] = g;
                    px[3] = mask_alpha(mask, y, x);
                }
            }
            (RowPlan::Rgb, MaskPlan::Opaque) => {
                for (rgb, px) in base_row.chunks_exact(3).zip(row_buf.chunks_exact_mut(4)) {
                    px[0] = rgb[0];
                    px[1] = rgb[1];
                    px[2] = rgb[2];
                    px[3] = 255;
                }
            }
            (
                RowPlan::Rgb,
                MaskPlan::Bits8 {
                    data,
                    stride,
                    lut: m_lut,
                },
            ) => {
                let mask_row = &data[y * *stride..(y + 1) * *stride];
                for ((rgb, &m_raw), px) in base_row
                    .chunks_exact(3)
                    .zip(mask_row.iter())
                    .zip(row_buf.chunks_exact_mut(4))
                {
                    px[0] = rgb[0];
                    px[1] = rgb[1];
                    px[2] = rgb[2];
                    px[3] = m_lut[usize::from(m_raw)];
                }
            }
            (RowPlan::Rgb, mask) => {
                for (x, (rgb, px)) in base_row
                    .chunks_exact(3)
                    .zip(row_buf.chunks_exact_mut(4))
                    .enumerate()
                {
                    px[0] = rgb[0];
                    px[1] = rgb[1];
                    px[2] = rgb[2];
                    px[3] = mask_alpha(mask, y, x);
                }
            }
            (RowPlan::Indexed { bits: 8, lut }, MaskPlan::Opaque) => {
                for (&code, px) in base_row.iter().zip(row_buf.chunks_exact_mut(4)) {
                    let rgb = lut[usize::from(code)];
                    px[0] = rgb[0];
                    px[1] = rgb[1];
                    px[2] = rgb[2];
                    px[3] = 255;
                }
            }
            (RowPlan::Indexed { bits: 8, lut }, mask) => {
                for (x, (&code, px)) in base_row.iter().zip(row_buf.chunks_exact_mut(4)).enumerate()
                {
                    let rgb = lut[usize::from(code)];
                    px[0] = rgb[0];
                    px[1] = rgb[1];
                    px[2] = rgb[2];
                    px[3] = mask_alpha(mask, y, x);
                }
            }
            (RowPlan::Indexed { bits, lut }, mask) => {
                for (x, px) in row_buf.chunks_exact_mut(4).enumerate() {
                    let code = match bits {
                        1 => usize::from((base_row[x >> 3] >> (7 - (x & 7))) & 0x01),
                        2 => usize::from((base_row[x >> 2] >> (6 - ((x & 3) << 1))) & 0x03),
                        4 => usize::from((base_row[x >> 1] >> (4 - ((x & 1) << 2))) & 0x0F),
                        _ => unreachable!(),
                    };
                    let rgb = lut[code];
                    px[0] = rgb[0];
                    px[1] = rgb[1];
                    px[2] = rgb[2];
                    px[3] = mask_alpha(mask, y, x);
                }
            }
        }

        writer.write_all(&row_buf).map_err(io_domain_error)?;
    }

    Ok(())
}

#[cfg(test)]
#[path = "viewer_image_tests.rs"]
mod tests;
