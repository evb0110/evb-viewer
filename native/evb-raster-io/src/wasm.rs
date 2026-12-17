use std::{cell::RefCell, slice};

use evb_native_support::{
    wasm_request_allocation::{
        WasmRequestAllocation, WASM_MAX_BUFFER_BYTES, WASM_REQUEST_ALLOCATION_ABI_VERSION,
    },
    NativeErrorCode, NativeErrorEnvelope,
};

use crate::{
    codec_ops::{decode_png_op, decode_tiff_op, encode_png_op, encode_tiff_op},
    encode_png_fast, encode_tiff_rgba_strip_deflate, PixelBuffer, RasterError,
};

const REQUEST_VERSION: u8 = 1;
const REQUEST_HEADER_BYTES: usize = 12;
const REQUEST_HEADER_VERSION_OFFSET: usize = 0;
const REQUEST_HEADER_OP_OFFSET: usize = 1;
const REQUEST_HEADER_RESERVED_OFFSET: usize = 2;
const REQUEST_HEADER_WIDTH_OFFSET: usize = 4;
const REQUEST_HEADER_HEIGHT_OFFSET: usize = 8;
const OP_ENCODE_RGB_PNG_FAST: u8 = 1;
const OP_ENCODE_RGBA_TIFF_STRIP_DEFLATE: u8 = 2;
const OP_DECODE_PNG: u8 = 3;
const OP_ENCODE_PNG: u8 = 4;
const OP_DECODE_TIFF: u8 = 5;
const OP_ENCODE_TIFF: u8 = 6;

const WASM_PNG_MAX_DIMENSION: u32 = 40_000;
const WASM_PNG_MAX_PIXELS: u64 = 80_000_000;
const WASM_TIFF_STRIP_MAX_DIMENSION: u32 = 65_535;
const WASM_TIFF_STRIP_MAX_PIXELS: u64 = 80_000_000;

thread_local! {
    static REQUEST_ALLOCATION: WasmRequestAllocation = const { WasmRequestAllocation::new(WASM_MAX_BUFFER_BYTES) };
    static LAST_OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LAST_ERROR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn evb_wasm_request_allocation_abi_version() -> u32 {
    WASM_REQUEST_ALLOCATION_ABI_VERSION
}

#[no_mangle]
pub extern "C" fn evb_raster_io_alloc(len: usize) -> *mut u8 {
    REQUEST_ALLOCATION.with(|allocation| allocation.allocate(len))
}

/// Frees the active request allocation returned by `evb_raster_io_alloc`.
///
/// # Safety
/// `pointer` and `byte_length` must match the currently live allocation from
/// `evb_raster_io_alloc`.
#[no_mangle]
pub unsafe extern "C" fn evb_raster_io_free(pointer: *mut u8, byte_length: usize) {
    REQUEST_ALLOCATION.with(|allocation| allocation.free(pointer, byte_length));
}

/// Runs a binary-framed raster-encoding request stored in the active allocation.
///
/// # Safety
/// `request_pointer` must point to `request_len` initialized bytes returned by
/// `evb_raster_io_alloc`.
#[no_mangle]
pub unsafe extern "C" fn evb_raster_io_run(request_pointer: *const u8, request_len: usize) -> i32 {
    clear_last_result();
    if request_pointer.is_null() || request_len == 0 || request_len > WASM_MAX_BUFFER_BYTES {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::TooLarge,
            message: "Raster I/O WASM request exceeds the admission ceiling".to_string(),
        });
        return -1;
    }
    if !REQUEST_ALLOCATION.with(|allocation| allocation.matches(request_pointer, request_len)) {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::InvalidRequest,
            message: "Raster I/O WASM request does not match the live allocation".to_string(),
        });
        return -1;
    }
    let request = slice::from_raw_parts(request_pointer, request_len);
    match std::panic::catch_unwind(|| handle_wasm_request(request)) {
        Ok(Ok(output)) => {
            if output.len() > WASM_MAX_BUFFER_BYTES {
                set_error_envelope(NativeErrorEnvelope {
                    code: NativeErrorCode::TooLarge,
                    message: "Raster I/O WASM output exceeds the admission ceiling".to_string(),
                });
                return -1;
            }
            LAST_OUTPUT.with(|slot| *slot.borrow_mut() = output);
            0
        }
        Ok(Err(error)) => {
            let code = match &error {
                RasterError::Invalid(_) => NativeErrorCode::InvalidRequest,
                RasterError::TooLarge(_) => NativeErrorCode::TooLarge,
                RasterError::Io(_) => NativeErrorCode::Io,
            };
            set_error_envelope(NativeErrorEnvelope {
                code,
                message: error.to_string(),
            });
            -1
        }
        Err(payload) => {
            set_error_envelope(NativeErrorEnvelope::from_panic(payload));
            -1
        }
    }
}

#[no_mangle]
pub extern "C" fn evb_raster_io_output_ptr() -> *const u8 {
    LAST_OUTPUT.with(|slot| slot.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn evb_raster_io_output_len() -> usize {
    LAST_OUTPUT.with(|slot| slot.borrow().len())
}

#[no_mangle]
pub extern "C" fn evb_raster_io_error_ptr() -> *const u8 {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn evb_raster_io_error_len() -> usize {
    LAST_ERROR.with(|slot| slot.borrow().len())
}

pub(crate) fn handle_wasm_request(request: &[u8]) -> Result<Vec<u8>, RasterError> {
    if request.len() < REQUEST_HEADER_BYTES {
        return Err(RasterError::invalid(
            "Raster I/O WASM request header is truncated",
        ));
    }
    let version = request[REQUEST_HEADER_VERSION_OFFSET];
    if version != REQUEST_VERSION {
        return Err(RasterError::invalid(format!(
            "Unsupported raster I/O WASM request version: {version}"
        )));
    }
    let op = request[REQUEST_HEADER_OP_OFFSET];
    let reserved = u16::from_le_bytes(
        *request[REQUEST_HEADER_RESERVED_OFFSET..]
            .first_chunk()
            .ok_or_else(|| RasterError::invalid("Raster I/O WASM request header is truncated"))?,
    );
    let width = u32::from_le_bytes(
        *request[REQUEST_HEADER_WIDTH_OFFSET..]
            .first_chunk()
            .ok_or_else(|| RasterError::invalid("Raster I/O WASM request header is truncated"))?,
    );
    let height = u32::from_le_bytes(
        *request[REQUEST_HEADER_HEIGHT_OFFSET..]
            .first_chunk()
            .ok_or_else(|| RasterError::invalid("Raster I/O WASM request header is truncated"))?,
    );
    let payload = &request[REQUEST_HEADER_BYTES..];

    if op != OP_ENCODE_PNG && reserved != 0 {
        return Err(RasterError::invalid(
            "Raster I/O WASM request reserved header bytes must be zero",
        ));
    }

    match op {
        OP_ENCODE_RGB_PNG_FAST => encode_rgb_png_request(width, height, payload),
        OP_ENCODE_RGBA_TIFF_STRIP_DEFLATE => {
            encode_rgba_tiff_strip_deflate_request(width, height, payload)
        }
        OP_DECODE_PNG => decode_png_op(payload),
        OP_ENCODE_PNG => encode_png_op(width, height, reserved, payload),
        OP_DECODE_TIFF => decode_tiff_op(payload),
        OP_ENCODE_TIFF => encode_tiff_op(width, height, payload),
        _ => Err(RasterError::invalid(format!(
            "Unsupported raster I/O WASM operation: {op}"
        ))),
    }
}

fn validate_dimensions(
    width: u32,
    height: u32,
    channels: usize,
    max_dimension: u32,
    max_pixels: u64,
    payload_len: usize,
    label: &str,
) -> Result<(usize, usize, usize), RasterError> {
    if width == 0 || height == 0 {
        return Err(RasterError::invalid(format!(
            "{label} dimensions must be non-zero"
        )));
    }
    let pixels = u64::from(width) * u64::from(height);
    if width > max_dimension || height > max_dimension || pixels > max_pixels {
        return Err(RasterError::too_large(format!(
            "{label} dimensions exceed guardrails: {width}x{height}"
        )));
    }
    let width_usize = usize::try_from(width)
        .map_err(|_| RasterError::too_large(format!("{label} width overflow")))?;
    let height_usize = usize::try_from(height)
        .map_err(|_| RasterError::too_large(format!("{label} height overflow")))?;
    let row_bytes = width_usize
        .checked_mul(channels)
        .ok_or_else(|| RasterError::too_large(format!("{label} row byte overflow")))?;
    let expected_len = row_bytes
        .checked_mul(height_usize)
        .ok_or_else(|| RasterError::too_large(format!("{label} payload size overflow")))?;
    if payload_len != expected_len {
        return Err(RasterError::invalid(format!(
            "{label} payload length {payload_len} does not match {width}x{height} ({expected_len} bytes)"
        )));
    }
    Ok((width_usize, height_usize, row_bytes))
}

fn encode_rgb_png_request(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, RasterError> {
    let (width, height, stride) = validate_dimensions(
        width,
        height,
        3,
        WASM_PNG_MAX_DIMENSION,
        WASM_PNG_MAX_PIXELS,
        rgb.len(),
        "RGB PNG",
    )?;
    encode_png_fast(PixelBuffer::Rgb {
        width,
        height,
        stride,
        data: rgb,
    })
}

fn encode_rgba_tiff_strip_deflate_request(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<Vec<u8>, RasterError> {
    let (width, height, _) = validate_dimensions(
        width,
        height,
        4,
        WASM_TIFF_STRIP_MAX_DIMENSION,
        WASM_TIFF_STRIP_MAX_PIXELS,
        rgba.len(),
        "TIFF RGBA strip",
    )?;
    encode_tiff_rgba_strip_deflate(width, height, rgba)
}

fn set_error_envelope(envelope: NativeErrorEnvelope) {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = envelope.to_json().into_bytes());
}

fn clear_last_result() {
    LAST_OUTPUT.with(|slot| *slot.borrow_mut() = Vec::new());
    LAST_ERROR.with(|slot| slot.borrow_mut().clear());
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;
    use std::fs;
    use std::io::Cursor;
    use std::path::Path;

    use flate2::read::ZlibDecoder;
    use std::io::Read as _;

    use super::*;
    use crate::{decode_png, DecodeLimits};

    const REGENERATE: &str = "EVB_UPDATE_GENERATED=1 cargo test --manifest-path native/Cargo.toml -p evb-raster-io --features wasm --locked generated_wasm_typescript_is_current";

    fn generated_typescript() -> String {
        let mut output = format!(
            "// Generated from the evb-raster-io Rust WASM entry; do not edit.\n\
             // Regenerate with `{REGENERATE}`.\n\
             // Header field offsets are in bytes; multi-byte fields are little-endian.\n\n"
        );
        for (name, value) in [
            ("REQUEST_VERSION", usize::from(REQUEST_VERSION)),
            ("REQUEST_HEADER_BYTES", REQUEST_HEADER_BYTES),
            (
                "REQUEST_HEADER_VERSION_OFFSET",
                REQUEST_HEADER_VERSION_OFFSET,
            ),
            ("REQUEST_HEADER_OP_OFFSET", REQUEST_HEADER_OP_OFFSET),
            (
                "REQUEST_HEADER_RESERVED_OFFSET",
                REQUEST_HEADER_RESERVED_OFFSET,
            ),
            ("REQUEST_HEADER_WIDTH_OFFSET", REQUEST_HEADER_WIDTH_OFFSET),
            ("REQUEST_HEADER_HEIGHT_OFFSET", REQUEST_HEADER_HEIGHT_OFFSET),
            (
                "OP_ENCODE_RGB_PNG_FAST",
                usize::from(OP_ENCODE_RGB_PNG_FAST),
            ),
            (
                "OP_ENCODE_RGBA_TIFF_STRIP_DEFLATE",
                usize::from(OP_ENCODE_RGBA_TIFF_STRIP_DEFLATE),
            ),
            ("OP_DECODE_PNG", usize::from(OP_DECODE_PNG)),
            ("OP_ENCODE_PNG", usize::from(OP_ENCODE_PNG)),
            ("OP_DECODE_TIFF", usize::from(OP_DECODE_TIFF)),
            ("OP_ENCODE_TIFF", usize::from(OP_ENCODE_TIFF)),
        ] {
            writeln!(output, "export const RASTER_IO_{name} = {value};").unwrap();
        }
        output
    }

    #[test]
    fn generated_wasm_typescript_is_current() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/contracts/rasterIoWasm.generated.ts");
        let current = generated_typescript();
        if std::env::var_os("EVB_UPDATE_GENERATED").is_some_and(|value| value == "1") {
            fs::write(&path, current).unwrap();
            return;
        }
        let checked_in = fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(
            checked_in,
            current,
            "{} is stale; regenerate it with {REGENERATE}",
            path.display()
        );
    }

    fn build_request(op: u8, width: u32, height: u32, payload: &[u8]) -> Vec<u8> {
        let mut request = Vec::with_capacity(REQUEST_HEADER_BYTES + payload.len());
        request.push(REQUEST_VERSION);
        request.push(op);
        request.extend_from_slice(&0u16.to_le_bytes());
        request.extend_from_slice(&width.to_le_bytes());
        request.extend_from_slice(&height.to_le_bytes());
        request.extend_from_slice(payload);
        request
    }

    #[test]
    fn allocator_requires_exact_live_pointer_and_length() {
        assert_eq!(
            evb_wasm_request_allocation_abi_version(),
            WASM_REQUEST_ALLOCATION_ABI_VERSION
        );
        assert!(evb_raster_io_alloc(0).is_null());
        assert!(evb_raster_io_alloc(WASM_MAX_BUFFER_BYTES + 1).is_null());

        let pointer = evb_raster_io_alloc(17);
        assert!(!pointer.is_null());
        assert!(evb_raster_io_alloc(1).is_null());

        let status = unsafe { evb_raster_io_run(pointer, 16) };
        assert_eq!(status, -1);
        let envelope = LAST_ERROR.with(|slot| String::from_utf8(slot.borrow().clone()).unwrap());
        assert_eq!(
            envelope,
            r#"{"code":"invalid-request","message":"Raster I/O WASM request does not match the live allocation"}"#
        );

        unsafe { evb_raster_io_free(pointer, 16) };
        assert!(evb_raster_io_alloc(1).is_null());
        unsafe { evb_raster_io_free(pointer, 17) };
        let next_pointer = evb_raster_io_alloc(1);
        assert!(!next_pointer.is_null());
        unsafe { evb_raster_io_free(next_pointer, 1) };
    }

    #[test]
    fn wasm_rgb_png_round_trips_pixels_exactly() {
        let width = 13u32;
        let height = 9u32;
        let rgb: Vec<u8> = (0..(width * height * 3) as usize)
            .map(|i| ((i * 37 + 11) % 256) as u8)
            .collect();
        let request = build_request(OP_ENCODE_RGB_PNG_FAST, width, height, &rgb);
        let ptr = evb_raster_io_alloc(request.len());
        assert!(!ptr.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(request.as_ptr(), ptr, request.len());
            assert_eq!(evb_raster_io_run(ptr, request.len()), 0);
            let out_ptr = evb_raster_io_output_ptr();
            let out_len = evb_raster_io_output_len();
            let png = slice::from_raw_parts(out_ptr, out_len).to_vec();
            evb_raster_io_free(ptr, request.len());

            let decoded = decode_png(
                Cursor::new(&png),
                DecodeLimits {
                    max_pixels: 100_000,
                    max_dimension: 1_000,
                    max_compressed_bytes: 1_000_000,
                },
            )
            .unwrap();
            assert_eq!(decoded.rgb.width(), width as usize);
            assert_eq!(decoded.rgb.height(), height as usize);
            assert_eq!(decoded.rgb.data(), rgb.as_slice());
        }
    }

    #[test]
    fn wasm_tiff_rgba_strip_deflate_round_trips_pixels_and_alpha_exactly() {
        let width = 17u32;
        let height = 5u32;
        let rgba: Vec<u8> = (0..(width * height * 4) as usize)
            .map(|i| ((i * 53 + 7) % 256) as u8)
            .collect();
        let request = build_request(OP_ENCODE_RGBA_TIFF_STRIP_DEFLATE, width, height, &rgba);
        let ptr = evb_raster_io_alloc(request.len());
        assert!(!ptr.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(request.as_ptr(), ptr, request.len());
            assert_eq!(evb_raster_io_run(ptr, request.len()), 0);
            let out_ptr = evb_raster_io_output_ptr();
            let out_len = evb_raster_io_output_len();
            let compressed = slice::from_raw_parts(out_ptr, out_len).to_vec();
            evb_raster_io_free(ptr, request.len());

            let mut inflated = Vec::new();
            ZlibDecoder::new(Cursor::new(&compressed))
                .read_to_end(&mut inflated)
                .unwrap();
            let row_bytes = (width * 4) as usize;
            assert_eq!(inflated.len(), row_bytes * height as usize);
            for row in inflated.chunks_exact_mut(row_bytes) {
                for idx in 4..row_bytes {
                    row[idx] = row[idx].wrapping_add(row[idx - 4]);
                }
            }
            assert_eq!(inflated, rgba);
        }
    }

    #[test]
    fn wasm_rejects_bad_dimensions_and_mismatched_lengths() {
        assert!(matches!(
            handle_wasm_request(&build_request(OP_ENCODE_RGB_PNG_FAST, 0, 10, &[])),
            Err(RasterError::Invalid(_))
        ));
        assert!(matches!(
            handle_wasm_request(&build_request(
                OP_ENCODE_RGB_PNG_FAST,
                WASM_PNG_MAX_DIMENSION + 1,
                1,
                &[],
            )),
            Err(RasterError::TooLarge(_))
        ));
        assert!(matches!(
            handle_wasm_request(&build_request(OP_ENCODE_RGB_PNG_FAST, 2, 2, &[0u8; 11])),
            Err(RasterError::Invalid(_))
        ));
        assert!(matches!(
            handle_wasm_request(&build_request(
                OP_ENCODE_RGBA_TIFF_STRIP_DEFLATE,
                2,
                2,
                &[0u8; 15],
            )),
            Err(RasterError::Invalid(_))
        ));
        assert!(matches!(
            handle_wasm_request(&build_request(99, 1, 1, &[0u8; 4])),
            Err(RasterError::Invalid(_))
        ));
    }
}
