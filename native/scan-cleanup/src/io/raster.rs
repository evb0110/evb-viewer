//! Format-sniffing readers for cleanup raster inputs: PNG for browser-visible
//! surfaces and raw PPM P6 for pipeline-internal Poppler handoffs.
use super::{decode_limits, MAX_COMPRESSED_BYTES};
use evb_native_support::{bounded_io::read_file_bounded, NativeError, NativeErrorCode};
use evb_raster_io::{
    decode_p4, decode_png, decode_png_gray, decode_ppm, decode_ppm_gray, png_may_have_chroma,
    read_png_dimensions, read_ppm_dimensions,
};
use jbig2_codec::{decode_pdf_generic_source, DecodeLimits, Jbig2Error};
use scan_primitives::{GrayImage, RgbImage};
use std::{
    fs::File,
    io::{BufReader, Cursor, ErrorKind, Read, Write},
    path::Path,
};
use thiserror::Error;

pub use evb_raster_io::DecodedRaster;

#[derive(Debug, Error)]
pub enum RasterReadError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    TooLarge(String),
}

pub fn read_gray(
    path: &Path,
    max_pixels: u64,
    max_dimension: u32,
) -> Result<GrayImage, RasterReadError> {
    let (file, is_ppm) = open_sniffed(path)?;
    let limits = decode_limits(max_pixels, max_dimension);
    if is_ppm {
        decode_ppm_gray(file, limits)
    } else {
        decode_png_gray(file, limits)
    }
    .map_err(map_decoder_error)
}

pub(crate) fn bytes_may_have_chroma(
    bytes: &[u8],
    max_pixels: u64,
    max_dimension: u32,
) -> Result<bool, RasterReadError> {
    Ok(is_ppm_signature(bytes)
        || png_may_have_chroma(Cursor::new(bytes), decode_limits(max_pixels, max_dimension))
            .map_err(map_decoder_error)?)
}

pub fn read_foreground_selection(
    path: &Path,
    max_pixels: u64,
    max_dimension: u32,
) -> Result<GrayImage, RasterReadError> {
    read_foreground_selection_with_limit(path, max_pixels, max_dimension, MAX_COMPRESSED_BYTES)
}

fn read_foreground_selection_with_limit(
    path: &Path,
    max_pixels: u64,
    max_dimension: u32,
    max_compressed_bytes: usize,
) -> Result<GrayImage, RasterReadError> {
    if is_jbig2_selection_path(path) {
        let bytes = read_file_bounded(path, max_compressed_bytes, "raster input")
            .map_err(map_bounded_io_error)?;
        return decode_jbig2_selection(&bytes, max_pixels, max_dimension);
    }
    read_gray(path, max_pixels, max_dimension)
}

/// A selection mask extracted as a PDF JBIG2 generic region rather than a
/// raster; nothing in its bytes says so, so its file type names it.
pub fn is_jbig2_selection_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("jb2e"))
}

/// Decodes a selection mask the caller already holds, as
/// [`read_foreground_selection`] decodes the file: a JBIG2 generic region when
/// `jbig2` is set, otherwise a PNG or PPM raster.
pub fn decode_foreground_selection_bytes(
    bytes: &[u8],
    jbig2: bool,
    max_pixels: u64,
    max_dimension: u32,
) -> Result<GrayImage, RasterReadError> {
    if !jbig2 {
        return decode_gray_bytes(bytes, max_pixels, max_dimension);
    }
    if bytes.len() > MAX_COMPRESSED_BYTES {
        return Err(RasterReadError::TooLarge(format!(
            "raster input exceeds the {MAX_COMPRESSED_BYTES}-byte admission ceiling"
        )));
    }
    decode_jbig2_selection(bytes, max_pixels, max_dimension)
}

fn decode_jbig2_selection(
    bytes: &[u8],
    max_pixels: u64,
    max_dimension: u32,
) -> Result<GrayImage, RasterReadError> {
    let decoded = decode_pdf_generic_source(
        bytes,
        DecodeLimits::new(max_pixels).with_max_dimension(max_dimension),
    )
    // A selection that exceeds the caller's dimension or pixel budget is a
    // resource-limit rejection, not malformed input, so it must surface as
    // TooLarge to match the explicit post-decode check below and the error
    // taxonomy the batch adapter maps to NativeErrorCode::TooLarge. Only
    // genuinely malformed JBIG2 stays Invalid.
    .map_err(|error| match error {
        Jbig2Error::InvalidDimensions { width, height }
            if width > max_dimension || height > max_dimension =>
        {
            RasterReadError::TooLarge(format!(
                "decoded JBIG2 dimensions {width}x{height} exceed the limit of {max_dimension}"
            ))
        }
        Jbig2Error::PixelLimitExceeded { pixels, maximum } => RasterReadError::TooLarge(format!(
            "decoded JBIG2 has {pixels} pixels, exceeding the limit of {maximum}"
        )),
        other => RasterReadError::Invalid(other.to_string()),
    })?;
    // Defense in depth: the decoder already rejects oversized dimensions
    // from the header before allocating, so this can no longer trip, but it
    // keeps the guarantee explicit at the call site.
    if decoded.width > max_dimension || decoded.height > max_dimension {
        return Err(RasterReadError::TooLarge(format!(
            "decoded JBIG2 dimensions {}x{} exceed the limit of {}",
            decoded.width, decoded.height, max_dimension,
        )));
    }
    let width = decoded.width as usize;
    let height = decoded.height as usize;
    let stride = width.div_ceil(8);
    let mut samples = Vec::with_capacity(width.saturating_mul(height));
    for y in 0..height {
        for x in 0..width {
            let bit = decoded.rows[y * stride + x / 8] & (0x80 >> (x % 8));
            // JBIG2 bitmap one is a black PDF sample (zero opacity in a
            // default DeviceGray soft mask); bitmap zero is white/opaque.
            samples.push(if bit == 0 { 255 } else { 0 });
        }
    }
    GrayImage::from_vec(width, height, width, samples).ok_or_else(|| {
        RasterReadError::Invalid("decoded JBIG2 selection has invalid dimensions".to_string())
    })
}

pub fn read_image(
    path: &Path,
    max_pixels: u64,
    max_dimension: u32,
) -> Result<DecodedRaster, RasterReadError> {
    let (file, is_ppm) = open_sniffed(path)?;
    let limits = decode_limits(max_pixels, max_dimension);
    if is_ppm {
        decode_ppm(file, limits)
    } else {
        decode_png(file, limits)
    }
    .map_err(map_decoder_error)
}

/// Decodes a raster the caller already holds, sniffing PNG or PPM P6 by
/// signature exactly as [`read_image`] does for a file.
pub fn decode_image_bytes(
    bytes: &[u8],
    max_pixels: u64,
    max_dimension: u32,
) -> Result<DecodedRaster, RasterReadError> {
    let limits = decode_limits(max_pixels, max_dimension);
    if is_ppm_signature(bytes) {
        decode_ppm(Cursor::new(bytes), limits)
    } else {
        decode_png(Cursor::new(bytes), limits)
    }
    .map_err(map_decoder_error)
}

/// The gray plane of [`decode_image_bytes`], decoded as [`read_gray`] does.
pub fn decode_gray_bytes(
    bytes: &[u8],
    max_pixels: u64,
    max_dimension: u32,
) -> Result<GrayImage, RasterReadError> {
    if bytes.starts_with(b"P4\n") {
        return decode_p4(bytes, max_pixels, max_dimension).map_err(map_decoder_error);
    }
    let limits = decode_limits(max_pixels, max_dimension);
    if is_ppm_signature(bytes) {
        if let Some(gray) = try_decode_ppm_gray_slice_fast(bytes, max_pixels, max_dimension) {
            return Ok(gray);
        }
        decode_ppm_gray(Cursor::new(bytes), limits)
    } else {
        decode_png_gray(Cursor::new(bytes), limits)
    }
    .map_err(map_decoder_error)
}

/// Zero-copy slice fast path for standard 8-bit `P6` PPM (`maxval == 255`):
/// avoids the per-row `Cursor::read_exact` copy and pre-fill overhead while
/// computing the exact same BT.601 integer luma as `evb_raster_io::decode_ppm_gray`.
/// Any non-standard header, comment/truncation, or limit violation returns `None`
/// so the canonical decoder produces the exact error or scaled output.
fn try_decode_ppm_gray_slice_fast(
    bytes: &[u8],
    max_pixels: u64,
    max_dimension: u32,
) -> Option<GrayImage> {
    if bytes.len() < 9 || &bytes[0..2] != b"P6" || !bytes[2].is_ascii_whitespace() {
        return None;
    }
    let mut pos = 2usize;
    let skip_ws_and_comments = |pos: &mut usize| {
        while *pos < bytes.len() {
            let b = bytes[*pos];
            if b.is_ascii_whitespace() {
                *pos += 1;
            } else if b == b'#' {
                while *pos < bytes.len() && bytes[*pos] != b'\n' {
                    *pos += 1;
                }
            } else {
                break;
            }
        }
    };
    let read_u32 = |pos: &mut usize| -> Option<u32> {
        skip_ws_and_comments(pos);
        let start = *pos;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == start {
            return None;
        }
        std::str::from_utf8(&bytes[start..*pos]).ok()?.parse().ok()
    };
    let width = read_u32(&mut pos)?;
    let height = read_u32(&mut pos)?;
    let max_value = read_u32(&mut pos)?;
    if width == 0 || height == 0 || max_value != 255 {
        return None;
    }
    if width > max_dimension
        || height > max_dimension
        || (width as u64).checked_mul(height as u64)? > max_pixels
    {
        return None;
    }
    if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
        return None;
    }
    pos += 1;
    let w = width as usize;
    let h = height as usize;
    let pixel_count = w.checked_mul(h)?;
    let expected_rgb_bytes = pixel_count.checked_mul(3)?;
    if bytes.len().checked_sub(pos)? != expected_rgb_bytes {
        return None;
    }
    let rgb = &bytes[pos..];
    let mut gray_data = Vec::new();
    gray_data.try_reserve_exact(pixel_count).ok()?;
    gray_data.resize(pixel_count, 0);
    luma_rgb_slice_exact(&mut gray_data, rgb);
    GrayImage::from_vec(w, h, w, gray_data)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime; `pixels <= dst.len()` and `pixels * 3 <= rgb.len()`.
unsafe fn luma_rgb_slice_exact_avx2(dst: &mut [u8], rgb: &[u8], pixels: usize) -> usize {
    use core::arch::x86_64::{
        _mm256_add_epi16, _mm256_castsi256_si128, _mm256_cvtepu8_epi16, _mm256_extracti128_si256,
        _mm256_mullo_epi16, _mm256_set1_epi16, _mm256_srli_epi16, _mm_loadu_si128, _mm_or_si128,
        _mm_packus_epi16, _mm_setr_epi8, _mm_shuffle_epi8, _mm_storeu_si128,
    };
    let simd_blocks = pixels / 16;
    if simd_blocks == 0 {
        return 0;
    }
    let r_mask_a = _mm_setr_epi8(0, 3, 6, 9, 12, 15, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
    let r_mask_b = _mm_setr_epi8(-1, -1, -1, -1, -1, -1, 2, 5, 8, 11, 14, -1, -1, -1, -1, -1);
    let r_mask_c = _mm_setr_epi8(-1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 1, 4, 7, 10, 13);

    let g_mask_a = _mm_setr_epi8(1, 4, 7, 10, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
    let g_mask_b = _mm_setr_epi8(-1, -1, -1, -1, -1, 0, 3, 6, 9, 12, 15, -1, -1, -1, -1, -1);
    let g_mask_c = _mm_setr_epi8(-1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 2, 5, 8, 11, 14);

    let b_mask_a = _mm_setr_epi8(2, 5, 8, 11, 14, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
    let b_mask_b = _mm_setr_epi8(-1, -1, -1, -1, -1, 1, 4, 7, 10, 13, -1, -1, -1, -1, -1, -1);
    let b_mask_c = _mm_setr_epi8(-1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 0, 3, 6, 9, 12, 15);

    let w77 = _mm256_set1_epi16(77);
    let w150 = _mm256_set1_epi16(150);
    let w29 = _mm256_set1_epi16(29);
    let w128 = _mm256_set1_epi16(128);

    let mut src_ptr = rgb.as_ptr();
    let mut dst_ptr = dst.as_mut_ptr();
    for _ in 0..simd_blocks {
        let a = _mm_loadu_si128(src_ptr.cast());
        let b = _mm_loadu_si128(src_ptr.add(16).cast());
        let c = _mm_loadu_si128(src_ptr.add(32).cast());

        let r = _mm_or_si128(
            _mm_or_si128(_mm_shuffle_epi8(a, r_mask_a), _mm_shuffle_epi8(b, r_mask_b)),
            _mm_shuffle_epi8(c, r_mask_c),
        );
        let g = _mm_or_si128(
            _mm_or_si128(_mm_shuffle_epi8(a, g_mask_a), _mm_shuffle_epi8(b, g_mask_b)),
            _mm_shuffle_epi8(c, g_mask_c),
        );
        let bl = _mm_or_si128(
            _mm_or_si128(_mm_shuffle_epi8(a, b_mask_a), _mm_shuffle_epi8(b, b_mask_b)),
            _mm_shuffle_epi8(c, b_mask_c),
        );

        let r16 = _mm256_cvtepu8_epi16(r);
        let g16 = _mm256_cvtepu8_epi16(g);
        let b16 = _mm256_cvtepu8_epi16(bl);
        let sum = _mm256_add_epi16(
            _mm256_add_epi16(_mm256_mullo_epi16(r16, w77), _mm256_mullo_epi16(g16, w150)),
            _mm256_add_epi16(_mm256_mullo_epi16(b16, w29), w128),
        );
        let shifted = _mm256_srli_epi16::<8>(sum);
        let lo128 = _mm256_castsi256_si128(shifted);
        let hi128 = _mm256_extracti128_si256::<1>(shifted);
        _mm_storeu_si128(dst_ptr.cast(), _mm_packus_epi16(lo128, hi128));
        src_ptr = src_ptr.add(48);
        dst_ptr = dst_ptr.add(16);
    }
    simd_blocks * 16
}

#[inline]
fn luma_rgb_slice_exact(dst: &mut [u8], rgb: &[u8]) {
    let pixels = dst.len().min(rgb.len() / 3);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = {
        use core::arch::wasm32::{
            i8x16_shuffle, u16x8_add, u16x8_extend_high_u8x16, u16x8_extend_low_u8x16, u16x8_mul,
            u16x8_shr, u16x8_splat, u8x16_narrow_i16x8, v128_load, v128_store,
        };
        let simd_blocks = pixels / 16;
        if simd_blocks > 0 {
            let w77 = u16x8_splat(77);
            let w150 = u16x8_splat(150);
            let w29 = u16x8_splat(29);
            let w128 = u16x8_splat(128);
            let mut src_ptr = rgb.as_ptr();
            let mut dst_ptr = dst.as_mut_ptr();
            for _ in 0..simd_blocks {
                // SAFETY: `simd_blocks * 48 <= rgb.len()` and `simd_blocks * 16 <= dst.len()`.
                unsafe {
                    let a = v128_load(src_ptr.cast());
                    let b = v128_load(src_ptr.add(16).cast());
                    let c = v128_load(src_ptr.add(32).cast());

                    let r_ab = i8x16_shuffle::<0, 3, 6, 9, 12, 15, 18, 21, 24, 27, 30, 0, 0, 0, 0, 0>(
                        a, b,
                    );
                    let r = i8x16_shuffle::<0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 17, 20, 23, 26, 29>(
                        r_ab, c,
                    );

                    let g_ab =
                        i8x16_shuffle::<1, 4, 7, 10, 13, 16, 19, 22, 25, 28, 31, 0, 0, 0, 0, 0>(
                            a, b,
                        );
                    let g = i8x16_shuffle::<0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 18, 21, 24, 27, 30>(
                        g_ab, c,
                    );

                    let b_ab = i8x16_shuffle::<2, 5, 8, 11, 14, 17, 20, 23, 26, 29, 0, 0, 0, 0, 0, 0>(
                        a, b,
                    );
                    let bl = i8x16_shuffle::<0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 16, 19, 22, 25, 28, 31>(
                        b_ab, c,
                    );

                    let lo = u16x8_shr(
                        u16x8_add(
                            u16x8_add(
                                u16x8_mul(u16x8_extend_low_u8x16(r), w77),
                                u16x8_mul(u16x8_extend_low_u8x16(g), w150),
                            ),
                            u16x8_add(u16x8_mul(u16x8_extend_low_u8x16(bl), w29), w128),
                        ),
                        8,
                    );
                    let hi = u16x8_shr(
                        u16x8_add(
                            u16x8_add(
                                u16x8_mul(u16x8_extend_high_u8x16(r), w77),
                                u16x8_mul(u16x8_extend_high_u8x16(g), w150),
                            ),
                            u16x8_add(u16x8_mul(u16x8_extend_high_u8x16(bl), w29), w128),
                        ),
                        8,
                    );
                    v128_store(dst_ptr.cast(), u8x16_narrow_i16x8(lo, hi));
                    src_ptr = src_ptr.add(48);
                    dst_ptr = dst_ptr.add(16);
                }
            }
        }
        simd_blocks * 16
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    let done = {
        use core::arch::aarch64::{
            vcombine_u8, vdup_n_u8, vdupq_n_u8, vget_low_u8, vld3q_u8, vmlal_high_u8, vmlal_u8,
            vmull_high_u8, vmull_u8, vrshrn_n_u16, vst1q_u8,
        };
        let simd_blocks = pixels / 16;
        if simd_blocks > 0 {
            let mut src_ptr = rgb.as_ptr();
            let mut dst_ptr = dst.as_mut_ptr();
            // SAFETY: `simd_blocks * 48 <= rgb.len()` and `simd_blocks * 16 <= dst.len()`.
            unsafe {
                let w77_lo = vdup_n_u8(77);
                let w150_lo = vdup_n_u8(150);
                let w29_lo = vdup_n_u8(29);
                let w77_hi = vdupq_n_u8(77);
                let w150_hi = vdupq_n_u8(150);
                let w29_hi = vdupq_n_u8(29);
                for _ in 0..simd_blocks {
                    let rgb_v = vld3q_u8(src_ptr);
                    let mut acc_lo = vmull_u8(vget_low_u8(rgb_v.0), w77_lo);
                    acc_lo = vmlal_u8(acc_lo, vget_low_u8(rgb_v.1), w150_lo);
                    acc_lo = vmlal_u8(acc_lo, vget_low_u8(rgb_v.2), w29_lo);
                    let out_lo = vrshrn_n_u16::<8>(acc_lo);

                    let mut acc_hi = vmull_high_u8(rgb_v.0, w77_hi);
                    acc_hi = vmlal_high_u8(acc_hi, rgb_v.1, w150_hi);
                    acc_hi = vmlal_high_u8(acc_hi, rgb_v.2, w29_hi);
                    let out_hi = vrshrn_n_u16::<8>(acc_hi);

                    vst1q_u8(dst_ptr, vcombine_u8(out_lo, out_hi));
                    src_ptr = src_ptr.add(48);
                    dst_ptr = dst_ptr.add(16);
                }
            }
        }
        simd_blocks * 16
    };
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon")
    )))]
    let done = {
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: `is_x86_feature_detected!("avx2")` verified AVX2 support and
                // `pixels <= dst.len()` and `pixels * 3 <= rgb.len()`.
                unsafe { luma_rgb_slice_exact_avx2(dst, rgb, pixels) }
            } else {
                0usize
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            0usize
        }
    };
    let mut dst_rem = &mut dst[done..pixels];
    let mut rgb_rem = &rgb[done * 3..pixels * 3];
    while dst_rem.len() >= 4 && rgb_rem.len() >= 12 {
        let p = &rgb_rem[..12];
        dst_rem[0] = ((u32::from(p[0]) * 77 + u32::from(p[1]) * 150 + u32::from(p[2]) * 29 + 128)
            >> 8) as u8;
        dst_rem[1] = ((u32::from(p[3]) * 77 + u32::from(p[4]) * 150 + u32::from(p[5]) * 29 + 128)
            >> 8) as u8;
        dst_rem[2] = ((u32::from(p[6]) * 77 + u32::from(p[7]) * 150 + u32::from(p[8]) * 29 + 128)
            >> 8) as u8;
        dst_rem[3] = ((u32::from(p[9]) * 77 + u32::from(p[10]) * 150 + u32::from(p[11]) * 29 + 128)
            >> 8) as u8;
        dst_rem = &mut dst_rem[4..];
        rgb_rem = &rgb_rem[12..];
    }
    for (target, pixel) in dst_rem.iter_mut().zip(rgb_rem.chunks_exact(3)) {
        *target = ((u32::from(pixel[0]) * 77
            + u32::from(pixel[1]) * 150
            + u32::from(pixel[2]) * 29
            + 128)
            >> 8) as u8;
    }
}

pub(crate) fn is_ppm_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(b"P6")
}

pub fn read_dimensions(
    path: &Path,
    max_pixels: u64,
    max_dimension: u32,
) -> Result<(usize, usize), RasterReadError> {
    let (file, is_ppm) = open_sniffed(path)?;
    let limits = decode_limits(max_pixels, max_dimension);
    if is_ppm {
        read_ppm_dimensions(file, limits)
    } else {
        read_png_dimensions(file, limits)
    }
    .map_err(map_decoder_error)
}

/// The dimensions of a raster the caller already holds, read as
/// [`read_dimensions`] reads a file's.
pub fn decode_dimensions_bytes(
    bytes: &[u8],
    max_pixels: u64,
    max_dimension: u32,
) -> Result<(usize, usize), RasterReadError> {
    let limits = decode_limits(max_pixels, max_dimension);
    if is_ppm_signature(bytes) {
        read_ppm_dimensions(Cursor::new(bytes), limits)
    } else {
        read_png_dimensions(Cursor::new(bytes), limits)
    }
    .map_err(map_decoder_error)
}

pub fn encode_rgb_ppm(image: &RgbImage) -> Result<Vec<u8>, String> {
    validate_dimensions(image.width(), image.height())?;
    let mut bytes = Vec::with_capacity(image.data().len() + 32);
    write_rgb_ppm(&mut bytes, image)?;
    Ok(bytes)
}

fn write_rgb_ppm(out: &mut impl Write, image: &RgbImage) -> Result<(), String> {
    write!(out, "P6\n{} {}\n255\n", image.width(), image.height())
        .map_err(|error| error.to_string())?;
    out.write_all(image.data())
        .map_err(|error| error.to_string())
}

pub fn encode_gray_ppm(image: &GrayImage) -> Result<Vec<u8>, String> {
    validate_dimensions(image.width(), image.height())?;
    let mut bytes = Vec::with_capacity(image.width() * image.height() * 3 + 32);
    write_gray_ppm(&mut bytes, image)?;
    Ok(bytes)
}

fn write_gray_ppm(out: &mut impl Write, image: &GrayImage) -> Result<(), String> {
    let row_bytes = image
        .width()
        .checked_mul(3)
        .ok_or_else(|| "grayscale PPM row is too wide".to_string())?;
    write!(out, "P6\n{} {}\n255\n", image.width(), image.height())
        .map_err(|error| error.to_string())?;
    let mut row = vec![0; row_bytes];
    for y in 0..image.height() {
        let source = image.row(y);
        for (target, value) in row.chunks_exact_mut(3).zip(source.iter().copied()) {
            target.fill(value);
        }
        out.write_all(&row).map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub fn encode_gray_pgm(image: &GrayImage) -> Result<Vec<u8>, String> {
    validate_dimensions(image.width(), image.height())?;
    let mut bytes = Vec::with_capacity(image.width() * image.height() + 32);
    write_gray_pgm(&mut bytes, image)?;
    Ok(bytes)
}

fn write_gray_pgm(out: &mut impl Write, image: &GrayImage) -> Result<(), String> {
    write!(out, "P5\n{} {}\n255\n", image.width(), image.height())
        .map_err(|error| error.to_string())?;
    for y in 0..image.height() {
        out.write_all(image.row(y))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn validate_dimensions(width: usize, height: usize) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("cannot write a zero-dimension raster".to_string());
    }
    Ok(())
}

const RASTER_READ_BUFFER_BYTES: usize = 64 * 1024;

// Check the file signature so raster decoding does not depend on its suffix.
fn open_sniffed(path: &Path) -> Result<(impl Read, bool), RasterReadError> {
    let mut reader = BufReader::with_capacity(RASTER_READ_BUFFER_BYTES, File::open(path)?);
    let mut magic = [0u8; 2];
    let mut filled = 0;
    while filled < magic.len() {
        match reader.read(&mut magic[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let is_ppm = is_ppm_signature(&magic[..filled]);
    Ok((Cursor::new(magic).take(filled as u64).chain(reader), is_ppm))
}

fn map_decoder_error(error: evb_raster_io::RasterError) -> RasterReadError {
    match error {
        evb_raster_io::RasterError::TooLarge(message) => RasterReadError::TooLarge(message),
        evb_raster_io::RasterError::Invalid(message) => RasterReadError::Invalid(message),
        evb_raster_io::RasterError::Io(error) => RasterReadError::Io(error),
    }
}

fn map_bounded_io_error(error: NativeError) -> RasterReadError {
    match error.code {
        NativeErrorCode::TooLarge => RasterReadError::TooLarge(error.message),
        NativeErrorCode::Io => RasterReadError::Io(std::io::Error::other(error.message)),
        _ => RasterReadError::Invalid(error.message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::png::encode_gray;
    use evb_raster_io::RasterError;
    use std::fs;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("evb-raster-sniff-{}-{name}", std::process::id()))
    }

    #[test]
    fn dispatches_png_and_ppm_by_signature() {
        let mut gray = GrayImage::new(2, 1, 255);
        gray.set(0, 0, 0);
        let png_path = temp_path("input.png");
        fs::write(&png_path, encode_gray(&gray).unwrap()).unwrap();
        let ppm_path = temp_path("input.ppm");
        fs::write(&ppm_path, b"P6\n2 1\n255\n\x00\x00\x00\xff\xff\xff").unwrap();

        assert_eq!(read_dimensions(&png_path, 16, 16).unwrap(), (2, 1));
        assert_eq!(read_dimensions(&ppm_path, 16, 16).unwrap(), (2, 1));
        assert_eq!(read_gray(&png_path, 16, 16).unwrap().get(0, 0), 0);
        let decoded = read_image(&ppm_path, 16, 16).unwrap();
        assert_eq!(decoded.rgb.get(0, 0), [0, 0, 0]);
        assert_eq!(decoded.rgb.get(1, 0), [255, 255, 255]);

        assert_eq!(
            decode_image_bytes(&fs::read(&ppm_path).unwrap(), 16, 16).unwrap(),
            decoded
        );
        assert_eq!(
            decode_gray_bytes(&fs::read(&png_path).unwrap(), 16, 16).unwrap(),
            read_gray(&png_path, 16, 16).unwrap()
        );

        fs::remove_file(&png_path).unwrap();
        fs::remove_file(&ppm_path).unwrap();
    }

    #[test]
    fn gray_reads_carry_the_same_plane_as_full_reads_for_both_formats() {
        let mut source = GrayImage::new(5, 4, 255);
        for y in 0..source.height() {
            for x in 0..source.width() {
                source.set(x, y, (x * 37 + y * 91) as u8);
            }
        }
        let png_path = temp_path("plane.png");
        fs::write(&png_path, encode_gray(&source).unwrap()).unwrap();
        let ppm_path = temp_path("plane.ppm");
        let mut ppm = b"P6\n5 4\n255\n".to_vec();
        for y in 0..source.height() {
            for x in 0..source.width() {
                ppm.extend_from_slice(&[(x * 11) as u8, (y * 53) as u8, (x * 7 + y) as u8]);
            }
        }
        fs::write(&ppm_path, ppm).unwrap();

        for path in [&png_path, &ppm_path] {
            assert_eq!(
                read_gray(path, 64, 64).unwrap(),
                read_image(path, 64, 64).unwrap().gray,
                "gray plane diverged for {}",
                path.display()
            );
        }
        assert_eq!(read_gray(&png_path, 64, 64).unwrap(), source);

        fs::remove_file(&png_path).unwrap();
        fs::remove_file(&ppm_path).unwrap();
    }

    #[test]
    fn reads_pdf_embedded_jbig2_selection_samples_as_white_opacity() {
        let encoded = jbig2_codec::encode_pdf_generic(jbig2_codec::Bilevel {
            width: 8,
            height: 1,
            rows: &[0b1010_0000],
        })
        .unwrap();
        for extension in ["jb2e", "JB2E", "jB2e"] {
            let path = temp_path(&format!("selection.{extension}"));
            fs::write(&path, &encoded).unwrap();

            let selection = read_foreground_selection(&path, 64, 64).unwrap();

            assert_eq!(selection.width(), 8);
            assert_eq!(selection.height(), 1);
            assert_eq!(selection.get(0, 0), 0);
            assert_eq!(selection.get(1, 0), 255);
            assert_eq!(selection.get(2, 0), 0);
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn rejects_jbig2_selection_dimensions_above_the_limit_before_allocation() {
        let encoded = jbig2_codec::encode_pdf_generic(jbig2_codec::Bilevel {
            width: 8,
            height: 1,
            rows: &[0b1010_0000],
        })
        .unwrap();
        let path = temp_path("oversize-dimension-selection.jb2e");
        fs::write(&path, &encoded).unwrap();

        // The 8 px wide selection exceeds a 4 px dimension ceiling; the decoder
        // must reject it from the header rather than after allocating. An
        // over-limit selection is a resource-limit rejection, so it surfaces as
        // TooLarge (mapped to NativeErrorCode::TooLarge), not Invalid.
        let error = read_foreground_selection(&path, 64, 4).unwrap_err();

        assert!(
            matches!(error, RasterReadError::TooLarge(_)),
            "unexpected error: {error}"
        );
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn rejects_jbig2_selection_before_an_oversize_file_is_buffered() {
        let path = temp_path("oversize-selection.Jb2E");
        fs::write(&path, b"0123456789").unwrap();

        let error = read_foreground_selection_with_limit(&path, 64, 64, 9).unwrap_err();

        assert!(
            error.to_string().contains("9-byte"),
            "unexpected error: {error}"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn maps_shared_bounded_reader_errors_to_raster_categories() {
        let error = map_bounded_io_error(NativeError::new(
            NativeErrorCode::TooLarge,
            "raster input exceeded its admission ceiling",
        ));

        assert!(matches!(
            error,
            RasterReadError::TooLarge(message) if message.contains("admission ceiling")
        ));
    }

    #[test]
    fn rejects_ppm_inputs_beyond_the_pixel_guardrail() {
        let ppm_path = temp_path("oversized.ppm");
        fs::write(&ppm_path, b"P6\n4 4\n255\n").unwrap();
        let error = read_dimensions(&ppm_path, 8, 16).unwrap_err();
        assert!(matches!(&error, RasterReadError::TooLarge(_)));
        assert!(
            error.to_string().contains("guardrails"),
            "unexpected error: {error}"
        );
        fs::remove_file(&ppm_path).unwrap();
    }

    #[test]
    fn maps_decoder_error_variants_without_reclassifying_messages() {
        assert!(matches!(
            map_decoder_error(RasterError::TooLarge("oversized dimensions".to_string())),
            RasterReadError::TooLarge(message) if message == "oversized dimensions"
        ));
        assert!(matches!(
            map_decoder_error(RasterError::Invalid("dimensions exceed guardrails".to_string())),
            RasterReadError::Invalid(message) if message == "dimensions exceed guardrails"
        ));
        let io_error = std::io::Error::other("read failed");
        let mapped = map_decoder_error(RasterError::Io(io_error));
        assert!(matches!(
            mapped,
            RasterReadError::Io(error) if error.to_string() == "read failed"
        ));
    }

    #[test]
    fn rejects_png_inputs_beyond_the_pixel_guardrail() {
        let mut image = GrayImage::new(4, 4, 255);
        image.set(0, 0, 0);
        let png_path = temp_path("oversized.png");
        fs::write(&png_path, encode_gray(&image).unwrap()).unwrap();

        let error = read_dimensions(&png_path, 8, 16).unwrap_err();

        assert!(matches!(error, RasterReadError::TooLarge(_)));
        fs::remove_file(&png_path).unwrap();
    }

    #[test]
    fn writes_gray_planes_as_rgb_ppm_handoffs() {
        let mut source = GrayImage::new(2, 1, 255);
        source.set(0, 0, 17);
        source.set(1, 0, 231);
        let decoded = decode_image_bytes(&encode_gray_ppm(&source).unwrap(), 16, 16).unwrap();
        assert_eq!(decoded.rgb.get(0, 0), [17, 17, 17]);
        assert_eq!(decoded.rgb.get(1, 0), [231, 231, 231]);
    }

    #[test]
    fn writes_only_visible_samples_from_strided_gray_planes() {
        let mut source = GrayImage::with_stride(2, 2, 4, 199);
        source.set(0, 0, 17);
        source.set(1, 0, 231);
        source.set(0, 1, 43);
        source.set(1, 1, 87);
        let decoded = decode_image_bytes(&encode_gray_ppm(&source).unwrap(), 16, 16).unwrap();
        assert_eq!(decoded.rgb.get(0, 0), [17, 17, 17]);
        assert_eq!(decoded.rgb.get(1, 0), [231, 231, 231]);
        assert_eq!(decoded.rgb.get(0, 1), [43, 43, 43]);
        assert_eq!(decoded.rgb.get(1, 1), [87, 87, 87]);
        assert_eq!(
            encode_gray_pgm(&source).unwrap(),
            b"P5\n2 2\n255\n\x11\xe7\x2b\x57"
        );
    }

    #[test]
    fn rejects_zero_dimension_raster_outputs() {
        for image in [GrayImage::new(0, 1, 255), GrayImage::new(1, 0, 255)] {
            assert!(encode_gray_ppm(&image).is_err());
            assert!(encode_gray_pgm(&image).is_err());
        }
    }

    #[test]
    fn writes_gray_planes_as_single_channel_pgm_handoffs() {
        let mut source = GrayImage::new(2, 1, 255);
        source.set(0, 0, 17);
        source.set(1, 0, 231);
        let bytes = encode_gray_pgm(&source).unwrap();
        assert_eq!(bytes, b"P5\n2 1\n255\n\x11\xe7");
    }

    #[test]
    fn luma_rgb_slice_exact_matches_scalar_formula_across_simd_and_tail() {
        let pixels = 71usize;
        let mut rgb = vec![0u8; pixels * 3];
        for i in 0..pixels {
            rgb[i * 3] = ((i * 37 + 13) % 256) as u8;
            rgb[i * 3 + 1] = ((i * 73 + 191) % 256) as u8;
            rgb[i * 3 + 2] = ((i * 113 + 7) % 256) as u8;
        }
        rgb[0..3].copy_from_slice(&[0, 0, 0]);
        rgb[3..6].copy_from_slice(&[255, 255, 255]);
        rgb[6..9].copy_from_slice(&[255, 0, 0]);
        rgb[9..12].copy_from_slice(&[0, 255, 0]);
        rgb[12..15].copy_from_slice(&[0, 0, 255]);
        let mut actual = vec![0u8; pixels];
        luma_rgb_slice_exact(&mut actual, &rgb);
        let expected: Vec<u8> = rgb
            .chunks_exact(3)
            .map(|p| {
                ((u32::from(p[0]) * 77 + u32::from(p[1]) * 150 + u32::from(p[2]) * 29 + 128) >> 8)
                    as u8
            })
            .collect();
        assert_eq!(actual, expected);
    }
}
