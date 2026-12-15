use evb_native_support::{
    wasm_request_allocation::{WasmRequestAllocation, WASM_REQUEST_ALLOCATION_ABI_VERSION},
    NativeError, NativeErrorCode, NativeErrorEnvelope,
};
use std::{cell::RefCell, collections::HashMap, slice, str};

use crate::{
    is_output_limit_exceeded, write_pdf, FramePolicy, ImageCompression, ImageProcessing, ImageSpec,
    InputSource, JpegSizeGuardrail, PageSpec, PdfBuildOptions, PdfPageSize, PdfPageSpec, Result,
};

const REQUEST_MAGIC: &[u8; 4] = b"EPIC";
const REQUEST_VERSION_V1: u32 = 1;
const REQUEST_VERSION_V2: u32 = 2;
const REQUEST_VERSION_V3: u32 = 3;
const REQUEST_VERSION_V4: u32 = 4;
const REQUEST_VERSION_V5: u32 = REQUEST_VERSION_V4 + 1;
// V6 pages are compact manifest lines, the grammar desktop Scan Cleanup
// writes, whose planes name attachments carried in the request.
const REQUEST_VERSION_V6: u32 = 6;
// V7 is a thin envelope carrying an inner version (1..=5) and a target
// image page width in points, followed by the inner version's header and body.
const REQUEST_VERSION_V7: u32 = 7;
const PAGE_KIND_IMAGE: u32 = 1;
const PAGE_KIND_MASK: u32 = 2;
const PAGE_KIND_LAYERED: u32 = 3;
const PAGE_KIND_LAYERED_COLOR: u32 = 4;
const PAGE_KIND_BLACK_AND_WHITE: u32 = 5;
const PAGE_KIND_IMAGE_JPEG_WITH_FLATE_FALLBACK: u32 = 6;
// WASM32 Rust's allocation layout uses a signed pointer-sized length.
pub(crate) const MAX_REQUEST_BYTES: usize = i32::MAX as usize;

thread_local! {
    pub(crate) static REQUEST_ALLOCATION: WasmRequestAllocation = const { WasmRequestAllocation::new(MAX_REQUEST_BYTES) };
    pub(crate) static LAST_OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LAST_ERROR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

struct RequestHeader {
    options: PdfBuildOptions,
    item_count: usize,
}

#[no_mangle]
pub extern "C" fn evb_wasm_request_allocation_abi_version() -> u32 {
    WASM_REQUEST_ALLOCATION_ABI_VERSION
}

#[no_mangle]
pub extern "C" fn evb_pdf_image_combine_alloc(len: usize) -> *mut u8 {
    REQUEST_ALLOCATION.with(|allocation| allocation.allocate(len))
}

#[no_mangle]
pub unsafe extern "C" fn evb_pdf_image_combine_free(pointer: *mut u8, byte_length: usize) {
    REQUEST_ALLOCATION.with(|allocation| allocation.free(pointer, byte_length));
}

#[no_mangle]
pub unsafe extern "C" fn evb_pdf_image_combine_build_pdf(
    request_pointer: *const u8,
    request_len: usize,
) -> i32 {
    clear_last_result();
    if request_pointer.is_null() || request_len == 0 || request_len > MAX_REQUEST_BYTES {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::TooLarge,
            message: "Image-combine WASM request exceeds the admission ceiling".to_string(),
        });
        return -1;
    }
    if !REQUEST_ALLOCATION.with(|allocation| allocation.matches(request_pointer, request_len)) {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::InvalidRequest,
            message: "Image-combine WASM request does not match the live allocation".to_string(),
        });
        return -1;
    }
    let request = slice::from_raw_parts(request_pointer, request_len);
    match std::panic::catch_unwind(|| build_pdf_from_request(request)) {
        Ok(Ok(output)) => {
            LAST_OUTPUT.with(|slot| *slot.borrow_mut() = output);
            0
        }
        Ok(Err(error)) => {
            set_error_envelope(NativeErrorEnvelope::from_error(error.as_ref()));
            -1
        }
        Err(_) => {
            set_error_envelope(NativeErrorEnvelope {
                code: NativeErrorCode::Panic,
                message: "Native image combine panicked".to_string(),
            });
            -1
        }
    }
}

pub(crate) fn set_error_envelope(envelope: NativeErrorEnvelope) {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = envelope.to_json().into_bytes());
}
#[no_mangle]
pub extern "C" fn evb_pdf_image_combine_output_ptr() -> *const u8 {
    LAST_OUTPUT.with(|slot| slot.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn evb_pdf_image_combine_output_len() -> usize {
    LAST_OUTPUT.with(|slot| slot.borrow().len())
}

#[no_mangle]
pub extern "C" fn evb_pdf_image_combine_error_ptr() -> *const u8 {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn evb_pdf_image_combine_error_len() -> usize {
    LAST_ERROR.with(|slot| slot.borrow().len())
}

pub(crate) fn clear_last_result() {
    LAST_OUTPUT.with(|slot| *slot.borrow_mut() = Vec::new());
    LAST_ERROR.with(|slot| slot.borrow_mut().clear());
}

fn build_pdf_from_request(request: &[u8]) -> Result<Vec<u8>> {
    build_pdf_from_request_with_limit(request, u64::MAX)
}

fn build_pdf_from_request_with_limit(request: &[u8], max_output_bytes: u64) -> Result<Vec<u8>> {
    let (page_specs, mut options) = parse_request(request)?;
    options.max_output_bytes = max_output_bytes;
    write_pdf(Vec::new(), page_specs, &options, |_| {}).map_err(|error| {
        let is_typed_output_limit =
            error
                .downcast_ref::<NativeError>()
                .is_some_and(|native_error| {
                    native_error.code == NativeErrorCode::TooLarge
                        && native_error.message.contains("Combined PDF output exceeds")
                });
        if is_output_limit_exceeded(error.as_ref()) || is_typed_output_limit {
            Box::new(NativeError::new(
                NativeErrorCode::TooLarge,
                "Image-combine WASM output exceeds the admission ceiling",
            )) as Box<dyn std::error::Error>
        } else {
            error
        }
    })
}

fn parse_request(request: &[u8]) -> Result<(Vec<PdfPageSpec<'_>>, PdfBuildOptions)> {
    let mut offset = 0usize;
    if take_bytes(request, &mut offset, REQUEST_MAGIC.len())? != REQUEST_MAGIC {
        return Err("Invalid image-combine WASM request magic".into());
    }
    let version = read_u32_le(request, &mut offset)?;
    let (inner_version, image_page_width_points) = if version == REQUEST_VERSION_V7 {
        let inner = read_u32_le(request, &mut offset)?;
        if !(REQUEST_VERSION_V1..=REQUEST_VERSION_V5).contains(&inner) {
            return Err(Box::new(NativeError::new(
                NativeErrorCode::InvalidRequest,
                format!("Unsupported image-combine WASM V7 inner version: {inner}"),
            )));
        }
        let width = read_f64_le(request, &mut offset)?;
        let width = crate::validate_image_page_width_points(Some(width))?;
        (inner, width)
    } else if (REQUEST_VERSION_V1..=REQUEST_VERSION_V6).contains(&version) {
        (version, None)
    } else {
        return Err(format!("Unsupported image-combine WASM request version: {version}").into());
    };

    let mut header = parse_request_header(request, &mut offset)?;
    header.options.image_page_width_points = image_page_width_points;
    let page_specs = if inner_version <= REQUEST_VERSION_V2 {
        parse_v1_v2_page_specs(request, &mut offset, header.item_count, inner_version)?
    } else if inner_version == REQUEST_VERSION_V6 {
        parse_v6_page_specs(request, &mut offset, header.item_count)?
    } else {
        parse_v3_v5_page_specs(request, &mut offset, header.item_count, inner_version)?
    };
    if offset != request.len() {
        return Err("Trailing bytes in image-combine WASM request".into());
    }
    Ok((page_specs, header.options))
}

fn parse_request_header(request: &[u8], offset: &mut usize) -> Result<RequestHeader> {
    let default_dpi = match read_u32_le(request, offset)? {
        0 => None,
        value => Some(value),
    };
    let max_pages = read_usize_le(request, offset, "max_pages")?;
    let max_pixels = u64::from(read_u32_le(request, offset)?);
    let options = PdfBuildOptions {
        default_dpi,
        max_pages,
        max_pixels,
        // As on desktop: a photo raster has the header's limit, a bilevel mask
        // desktop's own, so a large scanned page stays a lossless mask.
        max_bilevel_pixels: crate::DEFAULT_MAX_BILEVEL_PIXELS,
        max_output_bytes: u64::MAX,
        allow_large_output: true,
        max_tiff_frames: read_usize_le(request, offset, "max_tiff_frames")?,
        provenance_stamp_hex: None,
        worker_threads: 1,
        ..PdfBuildOptions::default()
    };
    let item_count = read_usize_le(request, offset, "item_count")?;
    if item_count == 0 {
        return Err("At least one image input is required".into());
    }
    Ok(RequestHeader {
        options,
        item_count,
    })
}

// V5 page specs retain the v4 fields and add an image transform value as a
// u32 immediately after ppi_cap. Values 0, 90, 180, and 270 are rotations.
// Values 360, 450, 540, and 630 add a horizontal mirror to those rotations.
fn parse_v1_v2_page_specs<'a>(
    request: &'a [u8],
    offset: &mut usize,
    input_count: usize,
    version: u32,
) -> Result<Vec<PdfPageSpec<'a>>> {
    let mut page_specs = Vec::with_capacity(input_count);
    for _ in 0..input_count {
        let mut compression = ImageCompression::Auto;
        let mut processing = ImageProcessing::None;
        let mut page_size = None;
        if version == REQUEST_VERSION_V2 {
            let target_ppi = read_u16_range(request, offset, "target_ppi", 0, 600)?;
            let max_scale = read_u8_range(request, offset, "max_scale", 1, 4)?;
            let dark_speckle_area = read_u16_range(request, offset, "dark_speckle_area", 0, 256)?;
            let jpeg_quality = read_u8_range(request, offset, "jpeg_quality", 0, 100)?;
            let width_points = read_f64_le(request, offset)?;
            let height_points = read_f64_le(request, offset)?;
            if width_points != 0.0 || height_points != 0.0 {
                if !width_points.is_finite()
                    || !height_points.is_finite()
                    || width_points <= 0.0
                    || height_points <= 0.0
                {
                    return Err("Invalid image-combine WASM page size".into());
                }
                page_size = Some(PdfPageSize {
                    width_points,
                    height_points,
                });
            }
            if jpeg_quality > 0 {
                compression = ImageCompression::Jpeg {
                    quality: jpeg_quality,
                };
            }
            if target_ppi > 0 || dark_speckle_area > 0 {
                if jpeg_quality == 0 {
                    return Err("WASM image preprocessing requires JPEG quality".into());
                }
                let _ = max_scale;
                let _ = dark_speckle_area;
                processing = ImageProcessing::DownscaleToPpi {
                    ppi_cap: target_ppi.max(1),
                };
            }
        }
        page_specs.push(PageSpec::Image {
            page_size,
            placement: None,
            rotation_degrees: 0,
            image: ImageSpec {
                source: read_input_source(request, offset)?,
                compression,
                processing,
                size_guardrail: None,
            },
            frames: FramePolicy::All,
        });
    }
    Ok(page_specs)
}

fn parse_v3_v5_page_specs<'a>(
    request: &'a [u8],
    offset: &mut usize,
    page_count: usize,
    version: u32,
) -> Result<Vec<PdfPageSpec<'a>>> {
    let mut page_specs = Vec::with_capacity(page_count);
    for page_index in 0..page_count {
        let kind = read_u32_le(request, offset)?;
        let page_size = read_page_size(request, offset)?;
        let jpeg_quality = read_u8_range(request, offset, "jpeg_quality", 0, 100)?;
        let ppi_cap = read_u16_range(request, offset, "ppi_cap", 0, 1200)?;
        if version == REQUEST_VERSION_V3 {
            let _ = read_u32_le(request, offset)?;
        }
        let rotation_degrees = if version == REQUEST_VERSION_V5 {
            read_rotation_degrees(request, offset)?
        } else {
            0
        };
        let compression = if jpeg_quality > 0 {
            ImageCompression::Jpeg {
                quality: jpeg_quality,
            }
        } else {
            ImageCompression::Auto
        };
        let processing = if ppi_cap > 0 {
            ImageProcessing::DownscaleToPpi { ppi_cap }
        } else {
            ImageProcessing::None
        };

        page_specs.push(match kind {
            PAGE_KIND_IMAGE => PageSpec::Image {
                page_size: Some(page_size),
                placement: None,
                rotation_degrees,
                image: ImageSpec {
                    source: read_input_source(request, offset)?,
                    compression,
                    processing,
                    size_guardrail: (ppi_cap > 0).then_some(JpegSizeGuardrail {
                        page: page_index + 1,
                        log_json_progress: false,
                    }),
                },
                frames: FramePolicy::ExactlyOne,
            },
            // Desktop's `image-jpeg` manifest line: no resampling, no guardrail.
            PAGE_KIND_IMAGE_JPEG_WITH_FLATE_FALLBACK => {
                if jpeg_quality == 0 || ppi_cap != 0 {
                    return Err(
                        "JPEG-with-Flate pages need a JPEG quality of 1-100 and no PPI cap".into(),
                    );
                }
                PageSpec::Image {
                    page_size: Some(page_size),
                    placement: None,
                    rotation_degrees,
                    image: ImageSpec {
                        source: read_netpbm_source(request, offset, &[b"P5", b"P6"])?,
                        compression: ImageCompression::JpegWithFlateFallback {
                            quality: jpeg_quality,
                        },
                        processing: ImageProcessing::None,
                        size_guardrail: None,
                    },
                    frames: FramePolicy::ExactlyOne,
                }
            }
            // Desktop's `image-bw` manifest line.
            PAGE_KIND_BLACK_AND_WHITE => {
                if jpeg_quality != 0 || ppi_cap != 0 {
                    return Err("Black-and-white pages take no JPEG quality and no PPI cap".into());
                }
                PageSpec::Image {
                    page_size: Some(page_size),
                    placement: None,
                    rotation_degrees,
                    image: ImageSpec {
                        source: read_netpbm_source(request, offset, &[b"P5"])?,
                        compression: ImageCompression::Auto,
                        processing: ImageProcessing::BlackAndWhite,
                        size_guardrail: None,
                    },
                    frames: FramePolicy::ExactlyOne,
                }
            }
            PAGE_KIND_MASK => PageSpec::Mask {
                page_size,
                foreground_mask: read_input_source(request, offset)?,
            },
            PAGE_KIND_LAYERED => PageSpec::Layered {
                page_size,
                placement: None,
                background: ImageSpec {
                    source: read_input_source(request, offset)?,
                    compression,
                    processing: ImageProcessing::None,
                    size_guardrail: None,
                },
                foreground_mask: read_input_source(request, offset)?,
                foreground_color: None,
            },
            PAGE_KIND_LAYERED_COLOR => PageSpec::Layered {
                page_size,
                placement: None,
                background: ImageSpec {
                    source: read_input_source(request, offset)?,
                    compression,
                    processing: ImageProcessing::None,
                    size_guardrail: None,
                },
                foreground_mask: read_input_source(request, offset)?,
                foreground_color: if version == REQUEST_VERSION_V3 {
                    let _ = read_input_source(request, offset)?;
                    None
                } else {
                    Some([
                        read_u8_range(request, offset, "foreground_red", 0, 255)?,
                        read_u8_range(request, offset, "foreground_green", 0, 255)?,
                        read_u8_range(request, offset, "foreground_blue", 0, 255)?,
                    ])
                },
            },
            _ => return Err(format!("Unsupported image-combine WASM page kind: {kind}").into()),
        });
    }
    Ok(page_specs)
}

// V6: an attachment count, the attachments as named inputs, then one
// length-prefixed UTF-8 compact manifest line per page.
fn parse_v6_page_specs<'a>(
    request: &'a [u8],
    offset: &mut usize,
    page_count: usize,
) -> Result<Vec<PdfPageSpec<'a>>> {
    let attachment_count = read_usize_le(request, offset, "attachment_count")?;
    let mut attachments: HashMap<&'a str, &'a [u8]> = HashMap::new();
    for _ in 0..attachment_count {
        let InputSource::Bytes { file_name, data } = read_input_source(request, offset)? else {
            unreachable!("WASM inputs are bytes");
        };
        if attachments.insert(file_name, data).is_some() {
            return Err(format!("Duplicate image-combine WASM attachment: {file_name}").into());
        }
    }
    let resolve = |name: &str, line_number: usize| -> Result<InputSource<'a>> {
        attachments
            .get_key_value(name)
            .map(|(&file_name, &data)| InputSource::Bytes { file_name, data })
            .ok_or_else(|| {
                format!("Compact manifest line {line_number} names no attachment: {name}").into()
            })
    };
    let mut page_specs = Vec::with_capacity(page_count);
    for page_index in 0..page_count {
        let line_len = read_usize_le(request, offset, "line_len")?;
        let line = str::from_utf8(take_bytes(request, offset, line_len)?)?;
        page_specs.push(
            crate::compact_manifest_line::parse_compact_manifest_line_with(
                line,
                page_index + 1,
                page_index + 1,
                &resolve,
            )?,
        );
    }
    Ok(page_specs)
}

fn read_page_size(request: &[u8], offset: &mut usize) -> Result<PdfPageSize> {
    let width_points = read_f64_le(request, offset)?;
    let height_points = read_f64_le(request, offset)?;
    if !width_points.is_finite()
        || !height_points.is_finite()
        || width_points <= 0.0
        || height_points <= 0.0
    {
        return Err("Invalid image-combine WASM page size".into());
    }
    Ok(PdfPageSize {
        width_points,
        height_points,
    })
}

fn read_input_source<'a>(request: &'a [u8], offset: &mut usize) -> Result<InputSource<'a>> {
    let name_len = read_usize_le(request, offset, "name_len")?;
    let data_len = read_usize_le(request, offset, "data_len")?;
    let file_name = str::from_utf8(take_bytes(request, offset, name_len)?)?;
    let data = take_bytes(request, offset, data_len)?;
    Ok(InputSource::Bytes { file_name, data })
}

fn read_netpbm_source<'a>(
    request: &'a [u8],
    offset: &mut usize,
    magics: &[&[u8; 2]],
) -> Result<InputSource<'a>> {
    let source = read_input_source(request, offset)?;
    if matches!(&source, InputSource::Bytes { data, .. } if magics.iter().any(|magic| data.starts_with(*magic)))
    {
        return Ok(source);
    }
    Err("This image-combine WASM page kind needs a binary Netpbm render".into())
}

fn read_usize_le(request: &[u8], offset: &mut usize, label: &str) -> Result<usize> {
    usize::try_from(read_u32_le(request, offset)?)
        .map_err(|_| format!("Invalid image-combine WASM {label}").into())
}

fn read_u16_range(
    request: &[u8],
    offset: &mut usize,
    label: &str,
    min_value: u16,
    max_value: u16,
) -> Result<u16> {
    let value = read_u32_le(request, offset)?;
    let parsed = u16::try_from(value).map_err(|_| format!("Invalid image-combine WASM {label}"))?;
    if parsed < min_value || parsed > max_value {
        return Err(format!("Invalid image-combine WASM {label}").into());
    }
    Ok(parsed)
}

fn read_u8_range(
    request: &[u8],
    offset: &mut usize,
    label: &str,
    min_value: u8,
    max_value: u8,
) -> Result<u8> {
    let value = read_u32_le(request, offset)?;
    let parsed = u8::try_from(value).map_err(|_| format!("Invalid image-combine WASM {label}"))?;
    if parsed < min_value || parsed > max_value {
        return Err(format!("Invalid image-combine WASM {label}").into());
    }
    Ok(parsed)
}

fn read_rotation_degrees(request: &[u8], offset: &mut usize) -> Result<u16> {
    let value = read_u32_le(request, offset)?;
    match value {
        0 | 90 | 180 | 270 | 360 | 450 | 540 | 630 => Ok(value as u16),
        _ => Err("Invalid image-combine WASM rotation_degrees".into()),
    }
}

fn read_u32_le(request: &[u8], offset: &mut usize) -> Result<u32> {
    let bytes = take_bytes(request, offset, 4)?;
    Ok(u32::from_le_bytes(bytes.try_into()?))
}

fn read_f64_le(request: &[u8], offset: &mut usize) -> Result<f64> {
    let bytes = take_bytes(request, offset, 8)?;
    Ok(f64::from_le_bytes(bytes.try_into()?))
}

fn take_bytes<'a>(request: &'a [u8], offset: &mut usize, len: usize) -> Result<&'a [u8]> {
    let end = offset
        .checked_add(len)
        .ok_or("Invalid image-combine WASM request length")?;
    let bytes = request
        .get(*offset..end)
        .ok_or("Truncated image-combine WASM request")?;
    *offset = end;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PPM: &[u8] = b"P6\n1 1\n255\n\x10\x20\x30";
    const PBM: &[u8] = b"P4\n8 1\n\x80";

    fn v6_request(attachments: &[(&str, &[u8])], lines: &[&str]) -> Vec<u8> {
        let mut request = REQUEST_MAGIC.to_vec();
        for value in [REQUEST_VERSION_V6, 0, 16, 80_000_000, 1, lines.len() as u32] {
            request.extend_from_slice(&value.to_le_bytes());
        }
        request.extend_from_slice(&(attachments.len() as u32).to_le_bytes());
        for (name, data) in attachments {
            request.extend_from_slice(&(name.len() as u32).to_le_bytes());
            request.extend_from_slice(&(data.len() as u32).to_le_bytes());
            request.extend_from_slice(name.as_bytes());
            request.extend_from_slice(data);
        }
        for line in lines {
            request.extend_from_slice(&(line.len() as u32).to_le_bytes());
            request.extend_from_slice(line.as_bytes());
        }
        request
    }

    #[test]
    fn v6_builds_desktop_manifest_lines_from_named_attachments() {
        let request = v6_request(
            &[("mask.pbm", PBM), ("photo.ppm", PPM)],
            &[
                "image-bilevel\t72\t72\tmask.pbm",
                "image-jpeg\t72\t72\t85\tphoto.ppm\t0\t0\t36\t36",
                "layered-jpeg\t72\t72\t85\tphoto.ppm\tmask.pbm",
            ],
        );
        let pdf = build_pdf_from_request(&request).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(pdf.windows(8).any(|window| window == b"/Count 3"));
    }

    #[test]
    fn v6_placed_layers_keep_both_raster_grids_on_one_pdf_rectangle() {
        // A half-resolution plate and a full-resolution mask share the same
        // crop, offset from the bottom-left corner of the original sheet.
        let plate = b"P6\n3 2\n255\nabcdefghijklmnopqr";
        let mask = b"P4\n6 4\n\x10\x18\x28\x3c";
        let alpha = b"P5\n6 4\n255\nabcdefghijklmnopqrstuvwx";
        let request = v6_request(
            &[
                ("plate.ppm", plate),
                ("ink.pbm", mask),
                ("alpha.pgm", alpha),
            ],
            &[
                "layered-jpeg\t144\t180\t85\tplate.ppm\tink.pbm\t11.25\t21.5\t121\t101",
                "soft-layered-jpeg\t144\t180\t85\tplate.ppm\talpha.pgm\t11.25\t21.5\t121\t101",
            ],
        );
        let pdf = build_pdf_from_request(&request).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert_eq!(text.matches("/MediaBox [0 0 144.0000 180.0000]").count(), 2);
        assert_eq!(text.matches("/Width 3 /Height 2 ").count(), 2);
        // Stencil, soft foreground, and its separate alpha mask.
        assert_eq!(text.matches("/Width 6 /Height 4 ").count(), 3);
        for name in ["Bg1", "FgMask1", "Bg2", "FgSoft2"] {
            let draw = format!("q 121.0000 0 0 101.0000 11.2500 21.5000 cm /{name} Do Q");
            assert!(text.contains(&draw), "missing {draw}");
        }
    }

    #[test]
    fn v6_placed_layers_reject_invalid_rectangles_and_partial_coordinates() {
        for kind in ["layered-jpeg", "soft-layered-jpeg"] {
            for (fields, message) in [
                ("1\t0\t72\t72", "exceeds the page"),
                ("0\t1\t72\t72", "exceeds the page"),
                ("-1\t0\t72\t72", "Invalid placement x"),
                ("0\t0\t0\t72", "Invalid placement width"),
                ("0\t0\t72\tNaN", "Invalid placement height"),
                ("0\t0\t72", "field count"),
                ("0\t0\t72\t72\t0", "field count"),
            ] {
                let line = format!("{kind}\t72\t72\t85\tbg.ppm\tmask.pbm\t{fields}");
                let request = v6_request(&[("bg.ppm", PPM), ("mask.pbm", PBM)], &[&line]);
                let error = build_pdf_from_request(&request).unwrap_err();
                assert!(error.to_string().contains(message), "{line}: {error}");
            }
        }
    }

    #[test]
    fn v6_rejects_unknown_and_duplicate_attachments() {
        let unknown = v6_request(&[("mask.pbm", PBM)], &["image-bilevel\t72\t72\tother.pbm"]);
        assert!(build_pdf_from_request(&unknown)
            .unwrap_err()
            .to_string()
            .contains("names no attachment: other.pbm"));
        let duplicate = v6_request(
            &[("mask.pbm", PBM), ("mask.pbm", PBM)],
            &["image-bilevel\t72\t72\tmask.pbm"],
        );
        assert!(build_pdf_from_request(&duplicate)
            .unwrap_err()
            .to_string()
            .contains("Duplicate image-combine WASM attachment"));
    }

    #[test]
    fn allocator_requires_one_exact_live_pointer_and_length() {
        assert!(evb_pdf_image_combine_alloc(0).is_null());
        assert!(evb_pdf_image_combine_alloc(MAX_REQUEST_BYTES + 1).is_null());
        let pointer = evb_pdf_image_combine_alloc(17);
        assert!(!pointer.is_null());
        assert!(evb_pdf_image_combine_alloc(1).is_null());

        let status = unsafe { evb_pdf_image_combine_build_pdf(pointer, 16) };
        assert_eq!(status, -1);
        let envelope = LAST_ERROR.with(|slot| String::from_utf8(slot.borrow().clone()).unwrap());
        assert_eq!(
            envelope,
            r#"{"code":"invalid-request","message":"Image-combine WASM request does not match the live allocation"}"#
        );

        unsafe { evb_pdf_image_combine_free(pointer, 16) };
        assert!(evb_pdf_image_combine_alloc(1).is_null());
        unsafe { evb_pdf_image_combine_free(pointer, 17) };
        let next_pointer = evb_pdf_image_combine_alloc(1);
        assert!(!next_pointer.is_null());
        unsafe { evb_pdf_image_combine_free(next_pointer, 1) };
    }

    #[test]
    fn header_admits_desktop_bilevel_masks_beside_the_photo_limit() {
        let mut request = Vec::new();
        for value in [0_u32, 1, 80_000_000, 1, 1] {
            request.extend_from_slice(&value.to_le_bytes());
        }
        let header = parse_request_header(&request, &mut 0).unwrap();
        assert_eq!(header.options.max_pixels, 80_000_000);
        assert_eq!(
            header.options.max_bilevel_pixels,
            crate::DEFAULT_MAX_BILEVEL_PIXELS
        );
    }

    #[test]
    fn framing_offsets_reject_checked_arithmetic_overflow() {
        let mut offset = usize::MAX;
        let error = take_bytes(&[], &mut offset, 1).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid image-combine WASM request length"
        );
    }

    #[test]
    fn writer_stops_at_the_output_cap_with_a_typed_error() {
        let request = image_request(REQUEST_VERSION_V1, false);
        let error = build_pdf_from_request_with_limit(&request, 64).unwrap_err();
        let native_error = error.downcast_ref::<NativeError>().unwrap();
        assert_eq!(native_error.code, NativeErrorCode::TooLarge);
        assert_eq!(
            native_error.message,
            "Image-combine WASM output exceeds the admission ceiling"
        );
    }

    #[test]
    fn wasm_output_can_exceed_the_byte_returning_ipc_cap() {
        let scan = include_bytes!(
            "../../../tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg"
        );
        let mut jpeg = scan[..2].to_vec();
        for _ in 0..270 {
            jpeg.extend_from_slice(&[255, 254, 255, 255]);
            jpeg.extend(std::iter::repeat_n(65, 65533));
        }
        jpeg.extend_from_slice(&scan[2..]);
        let mut request = request_header(REQUEST_VERSION_V1, 1);
        request[16..20].copy_from_slice(&(crate::DEFAULT_MAX_IMAGE_PIXELS as u32).to_le_bytes());
        push_input(&mut request, "large-scan.jpg", &jpeg);
        let output = build_pdf_from_request(&request).unwrap();
        assert!(output.starts_with(b"%PDF-"));
        assert!(output.len() > 16 * 1024 * 1024);
    }

    #[test]
    fn clearing_wasm_output_releases_its_allocation() {
        LAST_OUTPUT.with(|slot| {
            *slot.borrow_mut() = Vec::with_capacity(1024);
        });

        clear_last_result();

        LAST_OUTPUT.with(|slot| {
            assert_eq!(slot.borrow().capacity(), 0);
        });
    }

    #[test]
    fn versions_one_through_five_map_to_page_specs_and_build() {
        let v1 = image_request(REQUEST_VERSION_V1, false);
        let (specs, options) = parse_request(&v1).unwrap();
        assert!(matches!(
            specs.as_slice(),
            [PageSpec::Image {
                frames: FramePolicy::All,
                ..
            }]
        ));
        assert!(write_pdf(Vec::new(), specs, &options, |_| {})
            .unwrap()
            .starts_with(b"%PDF-1.4"));

        let v2 = image_request(REQUEST_VERSION_V2, true);
        let (specs, options) = parse_request(&v2).unwrap();
        assert!(write_pdf(Vec::new(), specs, &options, |_| {})
            .unwrap()
            .windows(b"/DCTDecode".len())
            .any(|window| window == b"/DCTDecode"));

        let v3 = layered_color_request(REQUEST_VERSION_V3);
        let (specs, options) = parse_request(&v3).unwrap();
        assert!(matches!(
            specs.as_slice(),
            [PageSpec::Layered {
                foreground_color: None,
                ..
            }]
        ));
        assert!(write_pdf(Vec::new(), specs, &options, |_| {}).is_ok());

        let v4 = layered_color_request(REQUEST_VERSION_V4);
        let (specs, options) = parse_request(&v4).unwrap();
        assert!(matches!(
            specs.as_slice(),
            [PageSpec::Layered {
                foreground_color: Some([128, 16, 8]),
                ..
            }]
        ));
        let pdf = write_pdf(Vec::new(), specs, &options, |_| {}).unwrap();
        assert!(String::from_utf8_lossy(&pdf).contains("0.5020 0.0627 0.0314 rg"));

        let v5 = v5_image_request();
        let (specs, options) = parse_request(&v5).unwrap();
        assert!(matches!(
            specs.as_slice(),
            [PageSpec::Image {
                rotation_degrees: 90,
                frames: FramePolicy::ExactlyOne,
                ..
            }]
        ));
        let pdf = write_pdf(Vec::new(), specs, &options, |_| {}).unwrap();
        assert!(String::from_utf8_lossy(&pdf).contains("/Rotate 90"));
    }

    #[test]
    fn optimize_kinds_map_to_desktop_manifest_pages_and_build() {
        let pgm = gray_square_pgm();
        let jpeg = optimize_request(
            PAGE_KIND_IMAGE_JPEG_WITH_FLATE_FALLBACK,
            82,
            0,
            "page.ppm",
            PPM,
        );
        let (specs, options) = parse_request(&jpeg).unwrap();
        assert!(matches!(
            specs.as_slice(),
            [PageSpec::Image {
                image: ImageSpec {
                    compression: ImageCompression::JpegWithFlateFallback { quality: 82 },
                    processing: ImageProcessing::None,
                    size_guardrail: None,
                    ..
                },
                frames: FramePolicy::ExactlyOne,
                ..
            }]
        ));
        assert!(write_pdf(Vec::new(), specs, &options, |_| {})
            .unwrap()
            .starts_with(b"%PDF-"));

        let gray_jpeg = optimize_request(
            PAGE_KIND_IMAGE_JPEG_WITH_FLATE_FALLBACK,
            60,
            0,
            "page.pgm",
            &pgm,
        );
        let (specs, options) = parse_request(&gray_jpeg).unwrap();
        assert!(write_pdf(Vec::new(), specs, &options, |_| {}).is_ok());

        let bw = optimize_request(PAGE_KIND_BLACK_AND_WHITE, 0, 0, "page.pgm", &pgm);
        let (specs, options) = parse_request(&bw).unwrap();
        assert!(matches!(
            specs.as_slice(),
            [PageSpec::Image {
                image: ImageSpec {
                    compression: ImageCompression::Auto,
                    processing: ImageProcessing::BlackAndWhite,
                    size_guardrail: None,
                    ..
                },
                ..
            }]
        ));
        let pdf = write_pdf(Vec::new(), specs, &options, |_| {}).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/BitsPerComponent 1"), "{text}");
    }

    #[test]
    fn optimize_kinds_reject_inconsistent_options_and_inputs() {
        let pgm = gray_square_pgm();
        let ppm_bw = optimize_request(PAGE_KIND_BLACK_AND_WHITE, 0, 0, "page.ppm", PPM);
        let bitmap_jpeg = optimize_request(
            PAGE_KIND_IMAGE_JPEG_WITH_FLATE_FALLBACK,
            82,
            0,
            "page.pbm",
            PBM,
        );
        for (request, message) in [
            (
                optimize_request(PAGE_KIND_BLACK_AND_WHITE, 60, 0, "page.pgm", &pgm),
                "Black-and-white pages take no JPEG quality and no PPI cap",
            ),
            (
                optimize_request(PAGE_KIND_BLACK_AND_WHITE, 0, 300, "page.pgm", &pgm),
                "Black-and-white pages take no JPEG quality and no PPI cap",
            ),
            (
                ppm_bw,
                "This image-combine WASM page kind needs a binary Netpbm render",
            ),
            (
                optimize_request(
                    PAGE_KIND_IMAGE_JPEG_WITH_FLATE_FALLBACK,
                    0,
                    0,
                    "page.ppm",
                    PPM,
                ),
                "JPEG-with-Flate pages need a JPEG quality of 1-100 and no PPI cap",
            ),
            (
                optimize_request(
                    PAGE_KIND_IMAGE_JPEG_WITH_FLATE_FALLBACK,
                    82,
                    200,
                    "page.ppm",
                    PPM,
                ),
                "JPEG-with-Flate pages need a JPEG quality of 1-100 and no PPI cap",
            ),
            (
                bitmap_jpeg,
                "This image-combine WASM page kind needs a binary Netpbm render",
            ),
        ] {
            assert_eq!(parse_request(&request).err().unwrap().to_string(), message);
        }
    }

    #[test]
    fn preserves_parser_errors_and_request_ceiling_envelope() {
        let mut unsupported = request_header(99, 1);
        push_input(&mut unsupported, "page.ppm", PPM);
        assert_eq!(
            parse_request(&unsupported).err().unwrap().to_string(),
            "Unsupported image-combine WASM request version: 99"
        );

        let mut trailing = image_request(REQUEST_VERSION_V1, false);
        trailing.push(0);
        assert_eq!(
            parse_request(&trailing).err().unwrap().to_string(),
            "Trailing bytes in image-combine WASM request"
        );
        let mut truncated = image_request(REQUEST_VERSION_V1, false);
        truncated.pop();
        assert_eq!(
            parse_request(&truncated).err().unwrap().to_string(),
            "Truncated image-combine WASM request"
        );

        let dangling = std::ptr::NonNull::<u8>::dangling().as_ptr();
        let result = unsafe { evb_pdf_image_combine_build_pdf(dangling, MAX_REQUEST_BYTES + 1) };
        assert_eq!(result, -1);
        let envelope = LAST_ERROR.with(|slot| String::from_utf8(slot.borrow().clone()).unwrap());
        assert_eq!(
            envelope,
            r#"{"code":"too-large","message":"Image-combine WASM request exceeds the admission ceiling"}"#
        );
    }

    #[test]
    fn browser_wasm_request_rejects_fake_jpeg_scan_data() {
        let mut request = request_header(REQUEST_VERSION_V1, 1);
        push_input(
            &mut request,
            "fake.jpg",
            &[
                0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 8, 0, 1, 0, 1, 1, 1, 0x11, 0, 0xff, 0xda, 0, 8,
                1, 1, 0, 0, 0x3f, 0, 0x11, 0xff, 0xd9,
            ],
        );

        let error = build_pdf_from_request_with_limit(&request, u64::MAX).unwrap_err();
        let envelope = NativeErrorEnvelope::from_error(error.as_ref());

        assert_eq!(envelope.code, NativeErrorCode::NativeFailure);
        assert!(envelope.message.contains("not decodable"));
    }

    #[test]
    fn v7_envelope_wraps_v1_v2_and_v5_and_rejects_invalid_envelopes() {
        const TARGET_WIDTH: f64 = 595.276;

        fn wrap_v7(inner_request: &[u8], inner_version: u32, width: f64) -> Vec<u8> {
            assert_eq!(&inner_request[..4], REQUEST_MAGIC);
            let mut out = REQUEST_MAGIC.to_vec();
            push_u32(&mut out, REQUEST_VERSION_V7);
            push_u32(&mut out, inner_version);
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&inner_request[8..]);
            out
        }

        // V7 wrapping V1 (implicit size 1x1 at 72 DPI => 1x1 pt => 595.276 x 595.276 pt)
        let v1 = image_request(REQUEST_VERSION_V1, false);
        let v7_v1 = wrap_v7(&v1, REQUEST_VERSION_V1, TARGET_WIDTH);
        let (_, opts_v1) = parse_request(&v7_v1).unwrap();
        assert_eq!(opts_v1.image_page_width_points, Some(TARGET_WIDTH));
        let pdf_v1 = build_pdf_from_request(&v7_v1).unwrap();
        assert!(String::from_utf8_lossy(&pdf_v1).contains("/MediaBox [0 0 595.2760 595.2760]"));

        // V7 wrapping V2 (explicit 72x72 pt => 595.276 x 595.276 pt)
        let v2 = image_request(REQUEST_VERSION_V2, false);
        let v7_v2 = wrap_v7(&v2, REQUEST_VERSION_V2, TARGET_WIDTH);
        let (_, opts_v2) = parse_request(&v7_v2).unwrap();
        assert_eq!(opts_v2.image_page_width_points, Some(TARGET_WIDTH));
        let pdf_v2 = build_pdf_from_request(&v7_v2).unwrap();
        assert!(String::from_utf8_lossy(&pdf_v2).contains("/MediaBox [0 0 595.2760 595.2760]"));

        // V7 wrapping V5 (explicit 72x36 pt with rotation 90 => displayed width 36 => 1190.552 x 595.276 /Rotate 90)
        let v5 = v5_image_request();
        let v7_v5 = wrap_v7(&v5, REQUEST_VERSION_V5, TARGET_WIDTH);
        let (_, opts_v5) = parse_request(&v7_v5).unwrap();
        assert_eq!(opts_v5.image_page_width_points, Some(TARGET_WIDTH));
        let pdf_v5 = build_pdf_from_request(&v7_v5).unwrap();
        let pdf_v5_text = String::from_utf8_lossy(&pdf_v5);
        assert!(pdf_v5_text.contains("/MediaBox [0 0 1190.5520 595.2760] /Rotate 90"));

        // Invalid inner versions (0, 6, 7) rejected as InvalidRequest
        for bad_inner in [0u32, REQUEST_VERSION_V6, REQUEST_VERSION_V7] {
            let bad = wrap_v7(&v1, bad_inner, TARGET_WIDTH);
            let err = parse_request(&bad)
                .err()
                .expect("bad inner version should fail");
            let native = err
                .downcast_ref::<NativeError>()
                .expect("expected NativeError");
            assert_eq!(native.code, NativeErrorCode::InvalidRequest);
        }

        // Invalid widths (0, negative, NaN, infinities) rejected as InvalidRequest
        for bad_width in [0.0, -5.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let bad = wrap_v7(&v1, REQUEST_VERSION_V1, bad_width);
            let err = parse_request(&bad).err().expect("bad width should fail");
            let native = err
                .downcast_ref::<NativeError>()
                .expect("expected NativeError");
            assert_eq!(native.code, NativeErrorCode::InvalidRequest);
        }
    }

    fn image_request(version: u32, processed: bool) -> Vec<u8> {
        let mut request = request_header(version, 1);
        if version == REQUEST_VERSION_V2 {
            push_u32(&mut request, if processed { 300 } else { 0 });
            push_u32(&mut request, 1);
            push_u32(&mut request, 0);
            push_u32(&mut request, if processed { 85 } else { 0 });
            request.extend_from_slice(&72f64.to_le_bytes());
            request.extend_from_slice(&72f64.to_le_bytes());
        }
        push_input(&mut request, "page.ppm", PPM);
        request
    }

    fn v5_image_request() -> Vec<u8> {
        let mut request = request_header(REQUEST_VERSION_V5, 1);
        push_u32(&mut request, PAGE_KIND_IMAGE);
        request.extend_from_slice(&72f64.to_le_bytes());
        request.extend_from_slice(&36f64.to_le_bytes());
        push_u32(&mut request, 0);
        push_u32(&mut request, 0);
        push_u32(&mut request, 90);
        push_input(&mut request, "page.ppm", PPM);
        request
    }

    fn optimize_request(kind: u32, quality: u32, ppi_cap: u32, name: &str, data: &[u8]) -> Vec<u8> {
        let mut request = request_header(REQUEST_VERSION_V4, 1);
        push_u32(&mut request, kind);
        request.extend_from_slice(&72f64.to_le_bytes());
        request.extend_from_slice(&72f64.to_le_bytes());
        push_u32(&mut request, quality);
        push_u32(&mut request, ppi_cap);
        push_input(&mut request, name, data);
        request
    }

    /// A light 32x32 page with a dark square, so thresholding finds ink.
    fn gray_square_pgm() -> Vec<u8> {
        let mut pgm = b"P5\n32 32\n255\n".to_vec();
        pgm.extend((0..32 * 32).map(|index| {
            let (x, y) = (index % 32, index / 32);
            if (8..24).contains(&x) && (8..24).contains(&y) {
                20
            } else {
                235
            }
        }));
        pgm
    }

    fn layered_color_request(version: u32) -> Vec<u8> {
        let mut request = request_header(version, 1);
        push_u32(&mut request, PAGE_KIND_LAYERED_COLOR);
        request.extend_from_slice(&72f64.to_le_bytes());
        request.extend_from_slice(&72f64.to_le_bytes());
        push_u32(&mut request, 0);
        push_u32(&mut request, 0);
        if version == REQUEST_VERSION_V3 {
            push_u32(&mut request, 0xfeed_beef);
        }
        push_input(&mut request, "background.ppm", PPM);
        push_input(&mut request, "mask.pbm", PBM);
        if version == REQUEST_VERSION_V3 {
            push_input(&mut request, "legacy.pbm", b"discarded");
        } else {
            push_u32(&mut request, 128);
            push_u32(&mut request, 16);
            push_u32(&mut request, 8);
        }
        request
    }

    fn request_header(version: u32, count: u32) -> Vec<u8> {
        let mut request = REQUEST_MAGIC.to_vec();
        for value in [version, 72, 10, 1_000_000, 10, count] {
            push_u32(&mut request, value);
        }
        request
    }

    fn push_input(request: &mut Vec<u8>, name: &str, data: &[u8]) {
        push_u32(request, name.len() as u32);
        push_u32(request, data.len() as u32);
        request.extend_from_slice(name.as_bytes());
        request.extend_from_slice(data);
    }

    fn push_u32(request: &mut Vec<u8>, value: u32) {
        request.extend_from_slice(&value.to_le_bytes());
    }
}
