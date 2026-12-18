//! Metadata-only image commands and the separate range-backed RGBA sink.
//! Both check the same PDF resource and sample model before decoding.

use std::borrow::Cow;
use std::io::{BufWriter, Write};

use evb_image_codecs::pdf_image_samples::DecodedSamples;
use evb_native_support::NativeErrorCode;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};

use crate::page_sizes::{object_number, resolved_dictionary};
#[cfg(test)]
use crate::pdf_source::ViewerSourceSession;
use crate::pdf_source::{written_real, ByteSource, SourcePdf};
use crate::scan_cleanup_pdf::{
    canonical_transport_filter, catalog_has_non_device_output_intent, decode_polarity,
    decode_transport_stages, dict_has_or_unresolved_jbig2_globals, dictionary_value,
    has_default_color_space, has_embedded_opacity, image_bits, image_dimensions, image_filters,
    image_samples_read, interpolate, resolve_stream_with_id, ResourceScope, SampleCompatibility,
    MAX_TRANSPORT_FILTER_STAGES,
};
use crate::types::io_domain_error;
use crate::types::{domain_error, PdfObjectSource, Result};
use crate::viewer_paths::{
    BlendMode, DrawCommand, ExtGStateUpdate, LineCap, LineJoin, RenderingIntent, MAX_DASH_ARRAY_LEN,
};

use super::{validate_resource_name, Resources};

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
    #[serde(default)]
    pub target_width: Option<u32>,
    #[serde(default)]
    pub target_height: Option<u32>,
}

impl DecodePageImageRequest {
    pub(crate) fn target_size(&self) -> Option<(u32, u32)> {
        match (self.target_width, self.target_height) {
            (Some(w), Some(h)) => Some((w, h)),
            _ => None,
        }
    }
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
        pdf: &'a SourcePdf<S>,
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

/// Op 53 addresses an image through its page, never an arbitrary object id.
#[cfg(test)]
pub(crate) fn decode_page_image<S: ByteSource>(
    source: S,
    len: u64,
    request_json: &[u8],
    output: &mut impl Write,
) -> Result<DecodePageImageReport> {
    let mut session = ViewerSourceSession::request(source, len)?;
    crate::pdf_source::viewer::evb_decode_page_image(&mut session, request_json, output)
}

/// Validates an op 53 request.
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
    match (request.target_width, request.target_height) {
        (None, None) => {}
        (Some(tw), Some(th)) => {
            if tw == 0 || th == 0 {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "decodePageImageFile targetWidth and targetHeight must be non-zero",
                ));
            }
            if tw > MAX_VIEWER_IMAGE_DIMENSION || th > MAX_VIEWER_IMAGE_DIMENSION {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "decodePageImageFile target dimensions exceed limit",
                ));
            }
            if u64::from(tw) * u64::from(th) > request.max_pixels {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "decodePageImageFile target dimensions exceed maxPixels",
                ));
            }
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "decodePageImageFile requires both targetWidth and targetHeight",
            ));
        }
    }
    Ok(request)
}

/// Decodes the image `resource_path` names on the loaded page `page_id`.
pub(crate) fn decode_page_image_from_loaded<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_id: ObjectId,
    resource_path: &[u8],
    max_pixels: u64,
    target_size: Option<(u32, u32)>,
    output: &mut impl Write,
) -> Result<DecodePageImageReport> {
    decode_page_image_from_doc(
        &pdf.document,
        page_id,
        resource_path,
        max_pixels,
        target_size,
        &|id, s, limit| pdf.with_bytes(id, s, limit),
        output,
    )
}

fn decode_page_image_from_doc<'d>(
    doc: &'d Document,
    page_id: ObjectId,
    resource_name: &[u8],
    max_pixels: u64,
    target_size: Option<(u32, u32)>,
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

    let (out_width, out_height) = match target_size {
        Some((tw, th)) if tw < spec.width || th < spec.height => {
            (tw.min(spec.width), th.min(spec.height))
        }
        _ => (spec.width, spec.height),
    };

    let byte_length = u64::from(out_width)
        .checked_mul(u64::from(out_height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| domain_error(NativeErrorCode::TooLarge, "RGBA8 byte length overflow"))?;

    let mut writer = BufWriter::with_capacity(SINK_BUF_CAPACITY, output);
    if out_width == spec.width && out_height == spec.height {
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
    } else {
        stream_downsampled_rgba8_rows(
            spec.width,
            spec.height,
            out_width,
            out_height,
            &spec.color,
            &base_samples,
            indexed_palette.as_deref(),
            soft_mask_samples
                .as_ref()
                .map(|(samples, mask_spec)| (samples, *mask_spec)),
            &mut writer,
        )?;
    }
    writer.flush().map_err(io_domain_error)?;

    let is_mask = spec.color.is_mask();
    let has_alpha = is_mask || soft_mask_samples.is_some();

    Ok(DecodePageImageReport::Decoded {
        format: "rgba8",
        width: out_width,
        height: out_height,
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
        Object::Real(v) => written_real(f64::from(v)),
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
) -> std::result::Result<ExtGStateUpdate, &'static str> {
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

const fn build_1bit_rgba_lut(zero_px: [u8; 4], one_px: [u8; 4]) -> [[u8; 32]; 256] {
    let mut table = [[0u8; 32]; 256];
    let mut byte = 0usize;
    while byte < 256 {
        let mut bit = 0usize;
        while bit < 8 {
            let px = if (byte & (0x80 >> bit)) != 0 {
                one_px
            } else {
                zero_px
            };
            let dst = bit * 4;
            table[byte][dst] = px[0];
            table[byte][dst + 1] = px[1];
            table[byte][dst + 2] = px[2];
            table[byte][dst + 3] = px[3];
            bit += 1;
        }
        byte += 1;
    }
    table
}

/// 8-pixel RGBA8 expansion LUT for 1-bit `Stencil` (bit 1 -> alpha 255, bit 0 -> alpha 0).
/// XOR input byte with `0xFF` when `inverted == false`, or `0x00` when `inverted == true`.
static STENCIL_1BIT_LUT: [[u8; 32]; 256] =
    build_1bit_rgba_lut([255, 255, 255, 0], [255, 255, 255, 255]);

/// 8-pixel RGBA8 expansion LUT for 1-bit `DeviceGray` (bit 1 -> white 255, bit 0 -> black 0).
/// XOR input byte with `0x00` when `inverted == false`, or `0xFF` when `inverted == true`.
static GRAY_1BIT_LUT: [[u8; 32]; 256] = build_1bit_rgba_lut([0, 0, 0, 255], [255, 255, 255, 255]);

#[inline]
fn expand_1bit_row_lut(
    base_row: &[u8],
    w: usize,
    xor_mask: u8,
    lut: &[[u8; 32]; 256],
    row_buf: &mut [u8],
) {
    let full_bytes = w >> 3;
    for (dst, &byte) in row_buf[..full_bytes * 32]
        .chunks_exact_mut(32)
        .zip(&base_row[..full_bytes])
    {
        dst.copy_from_slice(&lut[usize::from(byte ^ xor_mask)]);
    }
    let rem = w & 7;
    if rem != 0 {
        let entry = &lut[usize::from(base_row[full_bytes] ^ xor_mask)];
        row_buf[full_bytes * 32..w * 4].copy_from_slice(&entry[..rem * 4]);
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
    if let (Some((mask_samples, _)), Some(stride)) = (soft_mask, mask_stride) {
        if mask_samples.data.len() < stride.saturating_mul(h) {
            return Err("decoded soft mask buffer is shorter than expected".into());
        }
    }

    for y in 0..h {
        let base_row = &base.data[y * base_stride..(y + 1) * base_stride];
        match *color {
            ImageColorKind::Stencil { inverted } => {
                // PDF 1.7 §8.9.6.2: sample 0 paints by default; Decode [1 0] flips it.
                let xor_mask = if inverted { 0x00 } else { 0xFF };
                expand_1bit_row_lut(base_row, w, xor_mask, &STENCIL_1BIT_LUT, &mut row_buf);
            }
            ImageColorKind::DeviceGray { bits, inverted } => match bits {
                1 => {
                    let xor_mask = if inverted { 0xFF } else { 0x00 };
                    expand_1bit_row_lut(base_row, w, xor_mask, &GRAY_1BIT_LUT, &mut row_buf);
                }
                2 => {
                    for (x, dst) in row_buf.chunks_exact_mut(4).enumerate() {
                        let shift = 6 - (x & 3) * 2;
                        let code = (base_row[x >> 2] >> shift) & 0x03;
                        let g = if inverted { 255 - code * 85 } else { code * 85 };
                        dst[0] = g;
                        dst[1] = g;
                        dst[2] = g;
                        dst[3] = 255;
                    }
                }
                4 => {
                    for (x, dst) in row_buf.chunks_exact_mut(4).enumerate() {
                        let shift = 4 - (x & 1) * 4;
                        let code = (base_row[x >> 1] >> shift) & 0x0F;
                        let g = if inverted { 255 - code * 17 } else { code * 17 };
                        dst[0] = g;
                        dst[1] = g;
                        dst[2] = g;
                        dst[3] = 255;
                    }
                }
                8 => {
                    if inverted {
                        for (dst, &raw) in row_buf.chunks_exact_mut(4).zip(base_row.iter().take(w))
                        {
                            let g = 255 - raw;
                            dst[0] = g;
                            dst[1] = g;
                            dst[2] = g;
                            dst[3] = 255;
                        }
                    } else {
                        for (dst, &g) in row_buf.chunks_exact_mut(4).zip(base_row.iter().take(w)) {
                            dst[0] = g;
                            dst[1] = g;
                            dst[2] = g;
                            dst[3] = 255;
                        }
                    }
                }
                _ => return Err("unsupported DeviceGray bit depth".into()),
            },
            ImageColorKind::DeviceRGB => {
                for (dst, src) in row_buf
                    .chunks_exact_mut(4)
                    .zip(base_row[..w * 3].chunks_exact(3))
                {
                    dst[0] = src[0];
                    dst[1] = src[1];
                    dst[2] = src[2];
                    dst[3] = 255;
                }
            }
            ImageColorKind::Indexed { hival, bits, .. } => {
                let palette = indexed_palette.ok_or("missing Indexed palette")?;
                let max_idx = usize::from(hival);
                for (x, dst) in row_buf.chunks_exact_mut(4).enumerate() {
                    let code = match bits {
                        1 => usize::from((base_row[x >> 3] >> (7 - (x & 7))) & 0x01),
                        2 => usize::from((base_row[x >> 2] >> (6 - (x & 3) * 2)) & 0x03),
                        4 => usize::from((base_row[x >> 1] >> (4 - (x & 1) * 4)) & 0x0F),
                        8 => usize::from(base_row[x]),
                        _ => return Err("unsupported Indexed bit depth".into()),
                    };
                    let idx = code.min(max_idx) * 3;
                    dst[0] = palette[idx];
                    dst[1] = palette[idx + 1];
                    dst[2] = palette[idx + 2];
                    dst[3] = 255;
                }
            }
        }

        if let (Some((mask_samples, mask_spec)), Some(stride)) = (soft_mask, mask_stride) {
            let mask_row = &mask_samples.data[y * stride..(y + 1) * stride];
            match mask_spec.bits {
                1 => {
                    for (x, dst) in row_buf.chunks_exact_mut(4).enumerate() {
                        let bit = (mask_row[x >> 3] & (0x80 >> (x & 7))) != 0;
                        dst[3] = if bit != mask_spec.inverted { 255 } else { 0 };
                    }
                }
                8 => {
                    if mask_spec.inverted {
                        for (dst, &raw) in row_buf.chunks_exact_mut(4).zip(mask_row.iter().take(w))
                        {
                            dst[3] = 255 - raw;
                        }
                    } else {
                        for (dst, &raw) in row_buf.chunks_exact_mut(4).zip(mask_row.iter().take(w))
                        {
                            dst[3] = raw;
                        }
                    }
                }
                _ => return Err("unsupported SMask bit depth".into()),
            }
        }

        writer.write_all(&row_buf).map_err(io_domain_error)?;
    }

    Ok(())
}

/// Exact integer box-filter span along one axis (in coordinates scaled by `out_len`).
/// Every output pixel spans total weight `src_len` (`w_first + (full_end - full_start) * out_len + w_last == src_len`).
#[derive(Clone, Copy)]
struct AxisSpan {
    first: usize,
    full_start: usize,
    full_end: usize,
    w_first: u32,
    w_last: u32,
}

fn build_axis_spans(src_len: usize, out_len: usize) -> Vec<AxisSpan> {
    let mut spans = Vec::with_capacity(out_len);
    for out_i in 0..out_len {
        let start_scaled = out_i * src_len;
        let end_scaled = (out_i + 1) * src_len;
        let first = start_scaled / out_len;
        let r0 = start_scaled % out_len;
        let full_end = end_scaled / out_len;
        let r1 = end_scaled % out_len;
        spans.push(AxisSpan {
            first,
            full_start: first + 1,
            full_end,
            w_first: (out_len - r0) as u32,
            w_last: r1 as u32,
        });
    }
    spans
}

#[inline]
fn for_each_y_row(y_span: AxisSpan, out_h: u32, mut f: impl FnMut(usize, u64)) {
    f(y_span.first, u64::from(y_span.w_first));
    let full_w = u64::from(out_h);
    for sy in y_span.full_start..y_span.full_end {
        f(sy, full_w);
    }
    if y_span.w_last != 0 {
        f(y_span.full_end, u64::from(y_span.w_last));
    }
}

/// Exact integer quotient `(numerator / total_weight) as u8` without integer division.
///
/// Valid whenever `1 <= total_weight <= 2^30` (`MAX_VIEWER_IMAGE_DIMENSION^2`) and
/// `numerator < 256 * total_weight <= 2^38 < 2^53`: `numerator` is exact in `f64`,
/// floating-point rounding on `q * (1 / D)` is at most `~2.5e-14`, while the minimum
/// gap below an integer boundary is `1 / D >= 9.3e-10 >> 1e-12`.
#[inline]
fn div_exact_u8(numerator: f64, inv_total: f64) -> u8 {
    (numerator * inv_total + 1e-12) as u8
}

/// Accumulates one MSB-first 1-bit source row into `vert[..sw]` with weight `wy`.
/// Uses 64-pixel `u64` words with all-zero skip, all-one vectorizable add, and
/// dual-polarity sparse bit scanning for mixed words.
#[inline]
fn accumulate_1bit_vertical(base_row: &[u8], sw: usize, wy: u16, vert: &mut [u16]) {
    let full_words = sw >> 6;
    for (word_idx, chunk) in base_row[..full_words * 8].chunks_exact(8).enumerate() {
        let word = u64::from_be_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        if word == 0 {
            continue;
        }
        let dst = &mut vert[word_idx * 64..word_idx * 64 + 64];
        if word == u64::MAX {
            for v in dst.iter_mut() {
                *v = v.wrapping_add(wy);
            }
            continue;
        }
        if word.count_ones() <= 32 {
            let mut m = word;
            while m != 0 {
                let k = m.leading_zeros() as usize;
                dst[k] = dst[k].wrapping_add(wy);
                m ^= 1u64 << (63 - k);
            }
        } else {
            for v in dst.iter_mut() {
                *v = v.wrapping_add(wy);
            }
            let mut m = !word;
            while m != 0 {
                let k = m.leading_zeros() as usize;
                dst[k] = dst[k].wrapping_sub(wy);
                m ^= 1u64 << (63 - k);
            }
        }
    }
    let tail_start = full_words * 64;
    for (offset, dst) in vert[tail_start..sw].iter_mut().enumerate() {
        let sx = tail_start + offset;
        let bit = (base_row[sx >> 3] >> (7 - (sx & 7))) & 1;
        if bit != 0 {
            *dst = dst.wrapping_add(wy);
        }
    }
}

#[inline]
fn build_prefix_u16(vert: &[u16], sw: usize, prefix: &mut [u32]) {
    let mut run = 0u32;
    prefix[0] = 0;
    for (&v, p) in vert[..sw].iter().zip(&mut prefix[1..=sw]) {
        run = run.wrapping_add(u32::from(v));
        *p = run;
    }
}

#[inline]
fn accumulate_8bit_gray_vertical(gray_row: &[u8], sw: usize, wy: u32, vert: &mut [u32]) {
    for (dst, &v) in vert[..sw].iter_mut().zip(&gray_row[..sw]) {
        *dst = dst.wrapping_add(u32::from(v).wrapping_mul(wy));
    }
}

#[inline]
fn build_prefix_u32(vert: &[u32], sw: usize, prefix: &mut [u64]) {
    let mut run = 0u64;
    prefix[0] = 0;
    for (&v, p) in vert[..sw].iter().zip(&mut prefix[1..=sw]) {
        run = run.wrapping_add(u64::from(v));
        *p = run;
    }
}

#[inline]
fn accumulate_rgb_vertical(rgb_row: &[u8], sw: usize, wy: u32, vert: &mut [[u32; 3]]) {
    for (dst, px) in vert[..sw].iter_mut().zip(rgb_row[..sw * 3].chunks_exact(3)) {
        dst[0] = dst[0].wrapping_add(u32::from(px[0]).wrapping_mul(wy));
        dst[1] = dst[1].wrapping_add(u32::from(px[1]).wrapping_mul(wy));
        dst[2] = dst[2].wrapping_add(u32::from(px[2]).wrapping_mul(wy));
    }
}

#[inline]
fn build_prefix_rgb(vert: &[[u32; 3]], sw: usize, prefix: &mut [[u64; 3]]) {
    let mut r = 0u64;
    let mut g = 0u64;
    let mut b = 0u64;
    prefix[0] = [0, 0, 0];
    for (&v, p) in vert[..sw].iter().zip(&mut prefix[1..=sw]) {
        r = r.wrapping_add(u64::from(v[0]));
        g = g.wrapping_add(u64::from(v[1]));
        b = b.wrapping_add(u64::from(v[2]));
        *p = [r, g, b];
    }
}

#[inline]
fn horizontal_span_sum(vert: &[u32], prefix: &[u64], span: &AxisSpan, ow_u64: u64) -> u64 {
    let full = prefix[span.full_end] - prefix[span.full_start];
    u64::from(vert[span.first]) * u64::from(span.w_first)
        + full * ow_u64
        + u64::from(vert[span.full_end]) * u64::from(span.w_last)
}

#[inline]
fn unpack_soft_mask_row(mask_row: &[u8], sw: usize, mask_spec: SoftMaskSpec, out: &mut [u8]) {
    match mask_spec.bits {
        1 => {
            for (x, dst) in out[..sw].iter_mut().enumerate() {
                let bit = (mask_row[x >> 3] & (0x80 >> (x & 7))) != 0;
                *dst = u8::from(bit != mask_spec.inverted);
            }
        }
        8 => {
            if mask_spec.inverted {
                for (dst, &raw) in out[..sw].iter_mut().zip(&mask_row[..sw]) {
                    *dst = 255 - raw;
                }
            } else {
                out[..sw].copy_from_slice(&mask_row[..sw]);
            }
        }
        _ => {}
    }
}

/// Streams exact alpha-weighted (premultiplied) area/box-filtered RGBA8888
/// pixels for images carrying a soft mask so fully transparent samples
/// never leak into visible reduced pixels.
///
/// With `MAX_VIEWER_IMAGE_DIMENSION = 2^15` and `MAX_IMAGE_PIXELS = 2^24`:
/// - `sum(wy) == src_h <= 2^15`, so `vert_a <= 2^15 * 255` and
///   `vert_c <= 2^15 * 255 * 255 = 2_130_739_200 < u32::MAX`.
/// - `sum_a <= 2^24 * 255 < 2^32` and `sum_c <= 2^24 * 65_025 < 2^40`, both exact in `u64`.
#[allow(clippy::too_many_arguments)]
fn stream_downsampled_masked_rgba8_rows(
    src_w: u32,
    src_h: u32,
    out_w: u32,
    out_h: u32,
    color: &ImageColorKind,
    base: &DecodedSamples,
    base_stride: usize,
    indexed_palette: Option<&[u8]>,
    mask_samples: &DecodedSamples,
    mask_spec: SoftMaskSpec,
    mask_stride: usize,
    writer: &mut impl Write,
) -> Result<()> {
    let is_1bit_mask = match mask_spec.bits {
        1 => true,
        8 => false,
        _ => return Err("unsupported SMask bit depth".into()),
    };
    let sw = src_w as usize;
    let sh = src_h as usize;
    let ow = out_w as usize;
    let row_rgba_bytes = ow
        .checked_mul(4)
        .ok_or_else(|| domain_error(NativeErrorCode::TooLarge, "RGBA8 row byte length overflow"))?;
    let mut row_buf = vec![0u8; row_rgba_bytes];

    let x_spans = build_axis_spans(sw, ow);
    let y_spans = build_axis_spans(sh, out_h as usize);
    let total_weight = u64::from(src_w) * u64::from(src_h);
    let half_total_f64 = (total_weight >> 1) as f64;
    let inv_total = 1.0_f64 / (total_weight as f64);
    let ow_u64 = u64::from(out_w);

    let mut unpack_alpha = vec![0u8; sw];
    let mut vert_a = vec![0u32; sw + 1];
    let mut prefix_a = vec![0u64; sw + 1];

    let is_gray = matches!(*color, ImageColorKind::DeviceGray { .. });
    let mut vert_gray = if is_gray {
        vec![0u32; sw + 1]
    } else {
        Vec::new()
    };
    let mut prefix_gray = if is_gray {
        vec![0u64; sw + 1]
    } else {
        Vec::new()
    };
    let mut vert_rgb = if !is_gray {
        vec![[0u32; 3]; sw + 1]
    } else {
        Vec::new()
    };
    let mut prefix_rgb = if !is_gray {
        vec![[0u64; 3]; sw + 1]
    } else {
        Vec::new()
    };

    for &y_span in &y_spans {
        vert_a[..sw].fill(0);
        match *color {
            ImageColorKind::Stencil { .. } => {
                return Err("stencil image cannot carry an SMask".into());
            }
            ImageColorKind::DeviceGray { bits, inverted } => {
                if !matches!(bits, 1 | 2 | 4 | 8) {
                    return Err("unsupported DeviceGray bit depth".into());
                }
                vert_gray[..sw].fill(0);
                for_each_y_row(y_span, out_h, |sy, wy| {
                    let wy = wy as u32;
                    let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                    let mask_row = &mask_samples.data[sy * mask_stride..(sy + 1) * mask_stride];
                    unpack_soft_mask_row(mask_row, sw, mask_spec, &mut unpack_alpha);
                    for (x, &alpha) in unpack_alpha.iter().enumerate() {
                        if alpha == 0 {
                            continue;
                        }
                        let g = match bits {
                            1 => {
                                let bit = (base_row[x >> 3] & (0x80 >> (x & 7))) != 0;
                                if bit != inverted {
                                    255u32
                                } else {
                                    0u32
                                }
                            }
                            2 => {
                                let raw = ((base_row[x >> 2] >> (6 - (x & 3) * 2)) & 0x03) * 85;
                                u32::from(if inverted { 255 - raw } else { raw })
                            }
                            4 => {
                                let raw = ((base_row[x >> 1] >> (4 - (x & 1) * 4)) & 0x0F) * 17;
                                u32::from(if inverted { 255 - raw } else { raw })
                            }
                            _ => {
                                let raw = base_row[x];
                                u32::from(if inverted { 255 - raw } else { raw })
                            }
                        };
                        let wa = wy * u32::from(alpha);
                        vert_a[x] += wa;
                        vert_gray[x] += wa * g;
                    }
                });
                build_prefix_u32(&vert_a, sw, &mut prefix_a);
                build_prefix_u32(&vert_gray, sw, &mut prefix_gray);
                for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                    let sum_a = horizontal_span_sum(&vert_a, &prefix_a, span, ow_u64);
                    if sum_a == 0 {
                        dst.fill(0);
                        continue;
                    }
                    let alpha_num = if is_1bit_mask {
                        (sum_a as f64) * 255.0
                    } else {
                        sum_a as f64
                    };
                    let out_a = div_exact_u8(alpha_num + half_total_f64, inv_total);
                    if out_a == 0 {
                        dst.fill(0);
                        continue;
                    }
                    let sum_g = horizontal_span_sum(&vert_gray, &prefix_gray, span, ow_u64);
                    let g = ((sum_g + (sum_a >> 1)) / sum_a) as u8;
                    dst[0] = g;
                    dst[1] = g;
                    dst[2] = g;
                    dst[3] = out_a;
                }
            }
            ImageColorKind::DeviceRGB => {
                vert_rgb[..sw].fill([0, 0, 0]);
                for_each_y_row(y_span, out_h, |sy, wy| {
                    let wy = wy as u32;
                    let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                    let mask_row = &mask_samples.data[sy * mask_stride..(sy + 1) * mask_stride];
                    unpack_soft_mask_row(mask_row, sw, mask_spec, &mut unpack_alpha);
                    for (x, (&alpha, px)) in unpack_alpha
                        .iter()
                        .zip(base_row[..sw * 3].chunks_exact(3))
                        .enumerate()
                    {
                        if alpha == 0 {
                            continue;
                        }
                        let wa = wy * u32::from(alpha);
                        vert_a[x] += wa;
                        vert_rgb[x][0] += wa * u32::from(px[0]);
                        vert_rgb[x][1] += wa * u32::from(px[1]);
                        vert_rgb[x][2] += wa * u32::from(px[2]);
                    }
                });
                build_prefix_u32(&vert_a, sw, &mut prefix_a);
                build_prefix_rgb(&vert_rgb, sw, &mut prefix_rgb);
                for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                    let sum_a = horizontal_span_sum(&vert_a, &prefix_a, span, ow_u64);
                    if sum_a == 0 {
                        dst.fill(0);
                        continue;
                    }
                    let alpha_num = if is_1bit_mask {
                        (sum_a as f64) * 255.0
                    } else {
                        sum_a as f64
                    };
                    let out_a = div_exact_u8(alpha_num + half_total_f64, inv_total);
                    if out_a == 0 {
                        dst.fill(0);
                        continue;
                    }
                    let wf = u64::from(span.w_first);
                    let wl = u64::from(span.w_last);
                    let p0 = vert_rgb[span.first];
                    let p1 = vert_rgb[span.full_end];
                    let pf0 = prefix_rgb[span.full_start];
                    let pf1 = prefix_rgb[span.full_end];
                    let half_a = sum_a >> 1;
                    let r =
                        u64::from(p0[0]) * wf + (pf1[0] - pf0[0]) * ow_u64 + u64::from(p1[0]) * wl;
                    let g =
                        u64::from(p0[1]) * wf + (pf1[1] - pf0[1]) * ow_u64 + u64::from(p1[1]) * wl;
                    let b =
                        u64::from(p0[2]) * wf + (pf1[2] - pf0[2]) * ow_u64 + u64::from(p1[2]) * wl;
                    dst[0] = ((r + half_a) / sum_a) as u8;
                    dst[1] = ((g + half_a) / sum_a) as u8;
                    dst[2] = ((b + half_a) / sum_a) as u8;
                    dst[3] = out_a;
                }
            }
            ImageColorKind::Indexed { hival, bits, .. } => {
                let palette = indexed_palette.ok_or("missing Indexed palette")?;
                let max_idx = usize::from(hival);
                if !matches!(bits, 1 | 2 | 4 | 8) {
                    return Err("unsupported Indexed bit depth".into());
                }
                vert_rgb[..sw].fill([0, 0, 0]);
                for_each_y_row(y_span, out_h, |sy, wy| {
                    let wy = wy as u32;
                    let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                    let mask_row = &mask_samples.data[sy * mask_stride..(sy + 1) * mask_stride];
                    unpack_soft_mask_row(mask_row, sw, mask_spec, &mut unpack_alpha);
                    for (x, &alpha) in unpack_alpha.iter().enumerate() {
                        if alpha == 0 {
                            continue;
                        }
                        let code = match bits {
                            1 => usize::from((base_row[x >> 3] >> (7 - (x & 7))) & 0x01),
                            2 => usize::from((base_row[x >> 2] >> (6 - (x & 3) * 2)) & 0x03),
                            4 => usize::from((base_row[x >> 1] >> (4 - (x & 1) * 4)) & 0x0F),
                            _ => usize::from(base_row[x]),
                        };
                        let idx = code.min(max_idx) * 3;
                        let wa = wy * u32::from(alpha);
                        vert_a[x] += wa;
                        vert_rgb[x][0] += wa * u32::from(palette[idx]);
                        vert_rgb[x][1] += wa * u32::from(palette[idx + 1]);
                        vert_rgb[x][2] += wa * u32::from(palette[idx + 2]);
                    }
                });
                build_prefix_u32(&vert_a, sw, &mut prefix_a);
                build_prefix_rgb(&vert_rgb, sw, &mut prefix_rgb);
                for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                    let sum_a = horizontal_span_sum(&vert_a, &prefix_a, span, ow_u64);
                    if sum_a == 0 {
                        dst.fill(0);
                        continue;
                    }
                    let alpha_num = if is_1bit_mask {
                        (sum_a as f64) * 255.0
                    } else {
                        sum_a as f64
                    };
                    let out_a = div_exact_u8(alpha_num + half_total_f64, inv_total);
                    if out_a == 0 {
                        dst.fill(0);
                        continue;
                    }
                    let wf = u64::from(span.w_first);
                    let wl = u64::from(span.w_last);
                    let p0 = vert_rgb[span.first];
                    let p1 = vert_rgb[span.full_end];
                    let pf0 = prefix_rgb[span.full_start];
                    let pf1 = prefix_rgb[span.full_end];
                    let half_a = sum_a >> 1;
                    let r =
                        u64::from(p0[0]) * wf + (pf1[0] - pf0[0]) * ow_u64 + u64::from(p1[0]) * wl;
                    let g =
                        u64::from(p0[1]) * wf + (pf1[1] - pf0[1]) * ow_u64 + u64::from(p1[1]) * wl;
                    let b =
                        u64::from(p0[2]) * wf + (pf1[2] - pf0[2]) * ow_u64 + u64::from(p1[2]) * wl;
                    dst[0] = ((r + half_a) / sum_a) as u8;
                    dst[1] = ((g + half_a) / sum_a) as u8;
                    dst[2] = ((b + half_a) / sum_a) as u8;
                    dst[3] = out_a;
                }
            }
        }
        writer.write_all(&row_buf).map_err(io_domain_error)?;
    }

    Ok(())
}

/// Streams exact area/box-filtered RGBA8888 pixels directly from native samples
/// to `(out_w, out_h)` using only `O(out_w + src_w)` scratch memory.
#[allow(clippy::too_many_arguments)]
fn stream_downsampled_rgba8_rows(
    src_w: u32,
    src_h: u32,
    out_w: u32,
    out_h: u32,
    color: &ImageColorKind,
    base: &DecodedSamples,
    indexed_palette: Option<&[u8]>,
    soft_mask: Option<(&DecodedSamples, SoftMaskSpec)>,
    writer: &mut impl Write,
) -> Result<()> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let ow = out_w as usize;
    let oh = out_h as usize;

    let base_stride = sw
        .checked_mul(color.sample_components())
        .and_then(|v| v.checked_mul(usize::from(color.bits_per_component())))
        .map(|v| v.div_ceil(8))
        .ok_or("image row stride overflow")?;
    let mask_stride =
        soft_mask.map(|(_, mask_spec)| sw.saturating_mul(usize::from(mask_spec.bits)).div_ceil(8));

    if base.data.len() < base_stride.saturating_mul(sh) {
        return Err("decoded base image buffer is shorter than expected".into());
    }
    if let (Some((mask_samples, mask_spec)), Some(stride)) = (soft_mask, mask_stride) {
        if mask_samples.data.len() < stride.saturating_mul(sh) {
            return Err("decoded soft mask buffer is shorter than expected".into());
        }
        return stream_downsampled_masked_rgba8_rows(
            src_w,
            src_h,
            out_w,
            out_h,
            color,
            base,
            base_stride,
            indexed_palette,
            mask_samples,
            mask_spec,
            stride,
            writer,
        );
    }

    let row_rgba_bytes = ow
        .checked_mul(4)
        .ok_or_else(|| domain_error(NativeErrorCode::TooLarge, "RGBA8 row byte length overflow"))?;
    let mut row_buf = vec![0u8; row_rgba_bytes];

    let x_spans = build_axis_spans(sw, ow);
    let y_spans = build_axis_spans(sh, oh);
    let total_weight = u64::from(src_w) * u64::from(src_h);
    let total_weight_u32 = src_w * src_h;
    let half_total = total_weight >> 1;
    let half_total_f64 = half_total as f64;
    let inv_total = 1.0_f64 / (total_weight as f64);
    let max_8bit_total = total_weight * 255;
    let ow_u64 = u64::from(out_w);

    let needs_1bit_scratch = matches!(
        *color,
        ImageColorKind::Stencil { .. } | ImageColorKind::DeviceGray { bits: 1, .. }
    );
    let needs_gray_scratch = matches!(
        *color,
        ImageColorKind::DeviceGray {
            bits: 2 | 4 | 8,
            ..
        }
    );
    let needs_rgb_scratch = matches!(
        *color,
        ImageColorKind::DeviceRGB | ImageColorKind::Indexed { .. }
    );

    let mut vert_1bit = if needs_1bit_scratch {
        vec![0u16; sw + 1]
    } else {
        Vec::new()
    };
    let mut prefix_1bit = if needs_1bit_scratch {
        vec![0u32; sw + 1]
    } else {
        Vec::new()
    };
    let mut vert_gray = if needs_gray_scratch {
        vec![0u32; sw + 1]
    } else {
        Vec::new()
    };
    let mut prefix_gray = if needs_gray_scratch {
        vec![0u64; sw + 1]
    } else {
        Vec::new()
    };
    let mut vert_rgb = if needs_rgb_scratch {
        vec![[0u32; 3]; sw + 1]
    } else {
        Vec::new()
    };
    let mut prefix_rgb = if needs_rgb_scratch {
        vec![[0u64; 3]; sw + 1]
    } else {
        Vec::new()
    };
    let mut unpack_gray = match *color {
        ImageColorKind::DeviceGray { bits: 2 | 4, .. } => vec![0u8; sw],
        _ => Vec::new(),
    };
    let mut unpack_rgb = match *color {
        ImageColorKind::Indexed { .. } => vec![0u8; sw * 3],
        _ => Vec::new(),
    };

    for &y_span in &y_spans {
        match *color {
            ImageColorKind::Stencil { inverted } => {
                vert_1bit[..sw].fill(0);
                for_each_y_row(y_span, out_h, |sy, wy| {
                    let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                    accumulate_1bit_vertical(base_row, sw, wy as u16, &mut vert_1bit);
                });
                build_prefix_u16(&vert_1bit, sw, &mut prefix_1bit);
                for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                    let full =
                        prefix_1bit[span.full_end].wrapping_sub(prefix_1bit[span.full_start]);
                    let ones = u32::from(vert_1bit[span.first])
                        .wrapping_mul(span.w_first)
                        .wrapping_add(full.wrapping_mul(out_w))
                        .wrapping_add(
                            u32::from(vert_1bit[span.full_end]).wrapping_mul(span.w_last),
                        );
                    let active = if inverted {
                        ones
                    } else {
                        total_weight_u32.wrapping_sub(ones)
                    };
                    let alpha = div_exact_u8(f64::from(active) * 255.0 + half_total_f64, inv_total);
                    dst[0] = 255;
                    dst[1] = 255;
                    dst[2] = 255;
                    dst[3] = alpha;
                }
            }
            ImageColorKind::DeviceGray { bits, inverted } => match bits {
                1 => {
                    vert_1bit[..sw].fill(0);
                    for_each_y_row(y_span, out_h, |sy, wy| {
                        let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                        accumulate_1bit_vertical(base_row, sw, wy as u16, &mut vert_1bit);
                    });
                    build_prefix_u16(&vert_1bit, sw, &mut prefix_1bit);
                    for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                        let full =
                            prefix_1bit[span.full_end].wrapping_sub(prefix_1bit[span.full_start]);
                        let ones = u32::from(vert_1bit[span.first])
                            .wrapping_mul(span.w_first)
                            .wrapping_add(full.wrapping_mul(out_w))
                            .wrapping_add(
                                u32::from(vert_1bit[span.full_end]).wrapping_mul(span.w_last),
                            );
                        let active = if inverted {
                            total_weight_u32.wrapping_sub(ones)
                        } else {
                            ones
                        };
                        let g = div_exact_u8(f64::from(active) * 255.0 + half_total_f64, inv_total);
                        dst[0] = g;
                        dst[1] = g;
                        dst[2] = g;
                        dst[3] = 255;
                    }
                }
                2 => {
                    vert_gray[..sw].fill(0);
                    for_each_y_row(y_span, out_h, |sy, wy| {
                        let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                        for (x, dst) in unpack_gray.iter_mut().enumerate() {
                            let shift = 6 - (x & 3) * 2;
                            *dst = ((base_row[x >> 2] >> shift) & 0x03) * 85;
                        }
                        accumulate_8bit_gray_vertical(&unpack_gray, sw, wy as u32, &mut vert_gray);
                    });
                    build_prefix_u32(&vert_gray, sw, &mut prefix_gray);
                    for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                        let full =
                            prefix_gray[span.full_end].wrapping_sub(prefix_gray[span.full_start]);
                        let sum = u64::from(vert_gray[span.first])
                            .wrapping_mul(u64::from(span.w_first))
                            .wrapping_add(full.wrapping_mul(ow_u64))
                            .wrapping_add(
                                u64::from(vert_gray[span.full_end])
                                    .wrapping_mul(u64::from(span.w_last)),
                            );
                        let effective = if inverted {
                            max_8bit_total.wrapping_sub(sum)
                        } else {
                            sum
                        };
                        let g = div_exact_u8((effective as f64) + half_total_f64, inv_total);
                        dst[0] = g;
                        dst[1] = g;
                        dst[2] = g;
                        dst[3] = 255;
                    }
                }
                4 => {
                    vert_gray[..sw].fill(0);
                    for_each_y_row(y_span, out_h, |sy, wy| {
                        let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                        for (x, dst) in unpack_gray.iter_mut().enumerate() {
                            let shift = 4 - (x & 1) * 4;
                            *dst = ((base_row[x >> 1] >> shift) & 0x0F) * 17;
                        }
                        accumulate_8bit_gray_vertical(&unpack_gray, sw, wy as u32, &mut vert_gray);
                    });
                    build_prefix_u32(&vert_gray, sw, &mut prefix_gray);
                    for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                        let full =
                            prefix_gray[span.full_end].wrapping_sub(prefix_gray[span.full_start]);
                        let sum = u64::from(vert_gray[span.first])
                            .wrapping_mul(u64::from(span.w_first))
                            .wrapping_add(full.wrapping_mul(ow_u64))
                            .wrapping_add(
                                u64::from(vert_gray[span.full_end])
                                    .wrapping_mul(u64::from(span.w_last)),
                            );
                        let effective = if inverted {
                            max_8bit_total.wrapping_sub(sum)
                        } else {
                            sum
                        };
                        let g = div_exact_u8((effective as f64) + half_total_f64, inv_total);
                        dst[0] = g;
                        dst[1] = g;
                        dst[2] = g;
                        dst[3] = 255;
                    }
                }
                8 => {
                    vert_gray[..sw].fill(0);
                    for_each_y_row(y_span, out_h, |sy, wy| {
                        let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                        accumulate_8bit_gray_vertical(base_row, sw, wy as u32, &mut vert_gray);
                    });
                    build_prefix_u32(&vert_gray, sw, &mut prefix_gray);
                    for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                        let full =
                            prefix_gray[span.full_end].wrapping_sub(prefix_gray[span.full_start]);
                        let sum = u64::from(vert_gray[span.first])
                            .wrapping_mul(u64::from(span.w_first))
                            .wrapping_add(full.wrapping_mul(ow_u64))
                            .wrapping_add(
                                u64::from(vert_gray[span.full_end])
                                    .wrapping_mul(u64::from(span.w_last)),
                            );
                        let effective = if inverted {
                            max_8bit_total.wrapping_sub(sum)
                        } else {
                            sum
                        };
                        let g = div_exact_u8((effective as f64) + half_total_f64, inv_total);
                        dst[0] = g;
                        dst[1] = g;
                        dst[2] = g;
                        dst[3] = 255;
                    }
                }
                _ => return Err("unsupported DeviceGray bit depth".into()),
            },
            ImageColorKind::DeviceRGB => {
                vert_rgb[..sw].fill([0, 0, 0]);
                for_each_y_row(y_span, out_h, |sy, wy| {
                    let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                    accumulate_rgb_vertical(base_row, sw, wy as u32, &mut vert_rgb);
                });
                build_prefix_rgb(&vert_rgb, sw, &mut prefix_rgb);
                for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                    let wf = u64::from(span.w_first);
                    let wl = u64::from(span.w_last);
                    let p0 = vert_rgb[span.first];
                    let p1 = vert_rgb[span.full_end];
                    let pf0 = prefix_rgb[span.full_start];
                    let pf1 = prefix_rgb[span.full_end];
                    let r = u64::from(p0[0])
                        .wrapping_mul(wf)
                        .wrapping_add(pf1[0].wrapping_sub(pf0[0]).wrapping_mul(ow_u64))
                        .wrapping_add(u64::from(p1[0]).wrapping_mul(wl));
                    let g = u64::from(p0[1])
                        .wrapping_mul(wf)
                        .wrapping_add(pf1[1].wrapping_sub(pf0[1]).wrapping_mul(ow_u64))
                        .wrapping_add(u64::from(p1[1]).wrapping_mul(wl));
                    let b = u64::from(p0[2])
                        .wrapping_mul(wf)
                        .wrapping_add(pf1[2].wrapping_sub(pf0[2]).wrapping_mul(ow_u64))
                        .wrapping_add(u64::from(p1[2]).wrapping_mul(wl));
                    dst[0] = div_exact_u8((r as f64) + half_total_f64, inv_total);
                    dst[1] = div_exact_u8((g as f64) + half_total_f64, inv_total);
                    dst[2] = div_exact_u8((b as f64) + half_total_f64, inv_total);
                    dst[3] = 255;
                }
            }
            ImageColorKind::Indexed { hival, bits, .. } => {
                let palette = indexed_palette.ok_or("missing Indexed palette")?;
                let max_idx = usize::from(hival);
                if !matches!(bits, 1 | 2 | 4 | 8) {
                    return Err("unsupported Indexed bit depth".into());
                }
                vert_rgb[..sw].fill([0, 0, 0]);
                for_each_y_row(y_span, out_h, |sy, wy| {
                    let base_row = &base.data[sy * base_stride..(sy + 1) * base_stride];
                    for (x, dst) in unpack_rgb.chunks_exact_mut(3).enumerate() {
                        let code = match bits {
                            1 => usize::from((base_row[x >> 3] >> (7 - (x & 7))) & 0x01),
                            2 => usize::from((base_row[x >> 2] >> (6 - (x & 3) * 2)) & 0x03),
                            4 => usize::from((base_row[x >> 1] >> (4 - (x & 1) * 4)) & 0x0F),
                            _ => usize::from(base_row[x]),
                        };
                        let idx = code.min(max_idx) * 3;
                        dst[0] = palette[idx];
                        dst[1] = palette[idx + 1];
                        dst[2] = palette[idx + 2];
                    }
                    accumulate_rgb_vertical(&unpack_rgb, sw, wy as u32, &mut vert_rgb);
                });
                build_prefix_rgb(&vert_rgb, sw, &mut prefix_rgb);
                for (dst, span) in row_buf.chunks_exact_mut(4).zip(&x_spans) {
                    let wf = u64::from(span.w_first);
                    let wl = u64::from(span.w_last);
                    let p0 = vert_rgb[span.first];
                    let p1 = vert_rgb[span.full_end];
                    let pf0 = prefix_rgb[span.full_start];
                    let pf1 = prefix_rgb[span.full_end];
                    let r = u64::from(p0[0])
                        .wrapping_mul(wf)
                        .wrapping_add(pf1[0].wrapping_sub(pf0[0]).wrapping_mul(ow_u64))
                        .wrapping_add(u64::from(p1[0]).wrapping_mul(wl));
                    let g = u64::from(p0[1])
                        .wrapping_mul(wf)
                        .wrapping_add(pf1[1].wrapping_sub(pf0[1]).wrapping_mul(ow_u64))
                        .wrapping_add(u64::from(p1[1]).wrapping_mul(wl));
                    let b = u64::from(p0[2])
                        .wrapping_mul(wf)
                        .wrapping_add(pf1[2].wrapping_sub(pf0[2]).wrapping_mul(ow_u64))
                        .wrapping_add(u64::from(p1[2]).wrapping_mul(wl));
                    dst[0] = div_exact_u8((r as f64) + half_total_f64, inv_total);
                    dst[1] = div_exact_u8((g as f64) + half_total_f64, inv_total);
                    dst[2] = div_exact_u8((b as f64) + half_total_f64, inv_total);
                    dst[3] = 255;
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
