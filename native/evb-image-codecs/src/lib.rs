//! Shared pure-Rust and browser-WASM image codecs for PDF page operations
//! and image-to-PDF assembly.

#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod bilevel;
pub mod bmp;
pub mod ccitt;
pub mod gif_codec;
pub mod jpeg;
pub mod pdf_image_samples;
pub mod webp;

use std::error::Error;

use evb_native_support::{NativeError, NativeErrorCode};

pub use crate::jpeg::{recompress_jpeg, RecompressedJpeg};

pub const DEFAULT_MAX_IMAGE_PIXELS: u64 = 80_000_000;
/// A JPEG whose own bytes go into the PDF holds at most one checking plane
/// in memory, so it may be larger than a picture expanded to samples. The
/// browser keeps the common limit.
pub const MAX_PASSTHROUGH_JPEG_PIXELS: u64 = if cfg!(target_family = "wasm") {
    DEFAULT_MAX_IMAGE_PIXELS
} else {
    256_000_000
};
pub const CM_PER_INCH: f64 = 2.54;
pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// A decoded 8-bit opaque raster (composited onto white when the source
/// carried alpha or transparency), ready for PDF image encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedRaster {
    pub width: u32,
    pub height: u32,
    /// Interleaved RGB8 bytes (`width * height * 3`).
    pub rgb: Vec<u8>,
    pub dpi: Option<(u32, u32)>,
    pub icc_profile: Option<Vec<u8>>,
}

pub fn too_large_error(message: impl Into<String>) -> Box<dyn Error> {
    Box::new(NativeError::new(NativeErrorCode::TooLarge, message))
}

pub fn assert_pixel_limit(width: u32, height: u32, max_pixels: u64) -> Result<()> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0 || height == 0 || pixels > max_pixels {
        return Err(too_large_error(format!(
            "Image dimensions are too large to combine safely: {width}x{height}"
        )));
    }
    Ok(())
}

pub fn is_rgb_data_grayscale(pixels: &[u8], total_pixels: usize) -> bool {
    let Some(expected_len) = total_pixels.checked_mul(3) else {
        return false;
    };
    let Some(pixels) = pixels.get(..expected_len) else {
        return false;
    };

    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vandq_u8, vceqq_u8, vld3q_u8, vminvq_u8};
        let mut chunks = pixels.chunks_exact(48);
        for chunk in chunks.by_ref() {
            // SAFETY: `chunk` has exactly 48 bytes; NEON is baseline on aarch64.
            let eq = unsafe {
                let rgb = vld3q_u8(chunk.as_ptr());
                vminvq_u8(vandq_u8(vceqq_u8(rgb.0, rgb.1), vceqq_u8(rgb.0, rgb.2)))
            };
            if eq != 0xFF {
                return false;
            }
        }
        chunks
            .remainder()
            .chunks_exact(3)
            .all(|pixel| pixel[0] == pixel[1] && pixel[0] == pixel[2])
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut chunks = pixels.chunks_exact(12);
        for c in chunks.by_ref() {
            let diff = (c[0] ^ c[1])
                | (c[0] ^ c[2])
                | (c[3] ^ c[4])
                | (c[3] ^ c[5])
                | (c[6] ^ c[7])
                | (c[6] ^ c[8])
                | (c[9] ^ c[10])
                | (c[9] ^ c[11]);
            if diff != 0 {
                return false;
            }
        }
        chunks
            .remainder()
            .chunks_exact(3)
            .all(|pixel| pixel[0] == pixel[1] && pixel[0] == pixel[2])
    }
}

#[inline]
pub fn composite_channel_over_white(value: u8, alpha: u8) -> u8 {
    let num = u32::from(value) * u32::from(alpha) + 255 * u32::from(255 - alpha) + 127;
    // Exact division by 255 for all 0 <= num <= 65_279 (max here is 65_152).
    ((num.wrapping_add(1).wrapping_add(num >> 8)) >> 8) as u8
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn neon_composite_u8x16(
    v: std::arch::aarch64::uint8x16_t,
    a: std::arch::aarch64::uint8x16_t,
    inv_a: std::arch::aarch64::uint8x16_t,
    c255_8: std::arch::aarch64::uint8x8_t,
    c127_16: std::arch::aarch64::uint16x8_t,
    c1_16: std::arch::aarch64::uint16x8_t,
) -> std::arch::aarch64::uint8x16_t {
    use std::arch::aarch64::{
        vaddq_u16, vcombine_u8, vget_high_u8, vget_low_u8, vmlal_u8, vmull_u8, vshrn_n_u16,
        vshrq_n_u16,
    };
    let num_lo = vaddq_u16(
        vmlal_u8(
            vmull_u8(vget_low_u8(v), vget_low_u8(a)),
            vget_low_u8(inv_a),
            c255_8,
        ),
        c127_16,
    );
    let lo = vshrn_n_u16::<8>(vaddq_u16(
        vaddq_u16(num_lo, c1_16),
        vshrq_n_u16::<8>(num_lo),
    ));
    let num_hi = vaddq_u16(
        vmlal_u8(
            vmull_u8(vget_high_u8(v), vget_high_u8(a)),
            vget_high_u8(inv_a),
            c255_8,
        ),
        c127_16,
    );
    let hi = vshrn_n_u16::<8>(vaddq_u16(
        vaddq_u16(num_hi, c1_16),
        vshrq_n_u16::<8>(num_hi),
    ));
    vcombine_u8(lo, hi)
}

/// Composites a 4-bytes-per-pixel row with byte lanes `(ri, gi, bi, ai)` onto
/// white into interleaved RGB8 `dst_row`.
pub(crate) fn composite_4bpp_row_over_white(
    src_row: &[u8],
    dst_row: &mut [u8],
    ri: usize,
    gi: usize,
    bi: usize,
    ai: usize,
) {
    debug_assert!(ri < 4 && gi < 4 && bi < 4 && ai < 4);
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            uint8x16x3_t, vdup_n_u8, vdupq_n_u16, vdupq_n_u8, vld4q_u8, vst3q_u8, vsubq_u8,
        };
        let mut src_chunks = src_row.chunks_exact(64);
        let mut dst_chunks = dst_row.chunks_exact_mut(48);
        // SAFETY: NEON is baseline on aarch64; chunks are 64 and 48 bytes.
        unsafe {
            let c255_16 = vdupq_n_u8(255);
            let c255_8 = vdup_n_u8(255);
            let c127_16 = vdupq_n_u16(127);
            let c1_16 = vdupq_n_u16(1);
            for (src, dst) in src_chunks.by_ref().zip(dst_chunks.by_ref()) {
                let px = vld4q_u8(src.as_ptr());
                let lanes = [px.0, px.1, px.2, px.3];
                let a = lanes[ai];
                let inv_a = vsubq_u8(c255_16, a);
                let out = uint8x16x3_t(
                    neon_composite_u8x16(lanes[ri], a, inv_a, c255_8, c127_16, c1_16),
                    neon_composite_u8x16(lanes[gi], a, inv_a, c255_8, c127_16, c1_16),
                    neon_composite_u8x16(lanes[bi], a, inv_a, c255_8, c127_16, c1_16),
                );
                vst3q_u8(dst.as_mut_ptr(), out);
            }
        }
        for (src_px, dst_px) in src_chunks
            .remainder()
            .chunks_exact(4)
            .zip(dst_chunks.into_remainder().chunks_exact_mut(3))
        {
            let a = src_px[ai];
            dst_px[0] = composite_channel_over_white(src_px[ri], a);
            dst_px[1] = composite_channel_over_white(src_px[gi], a);
            dst_px[2] = composite_channel_over_white(src_px[bi], a);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for (src_px, dst_px) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3)) {
            let a = src_px[ai];
            dst_px[0] = composite_channel_over_white(src_px[ri], a);
            dst_px[1] = composite_channel_over_white(src_px[gi], a);
            dst_px[2] = composite_channel_over_white(src_px[bi], a);
        }
    }
}

/// Composites `pixel_count` RGBA8 pixels onto white in place (`3 * i <= 4 * i`).
pub fn composite_rgba_in_place_over_white(raw: &mut [u8], pixel_count: usize) {
    debug_assert!(raw.len() >= pixel_count * 4);
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            uint8x16x3_t, vdup_n_u8, vdupq_n_u16, vdupq_n_u8, vld4q_u8, vst3q_u8, vsubq_u8,
        };
        let ptr = raw.as_mut_ptr();
        // SAFETY: NEON is baseline on aarch64; `i * 4 + 64 <= raw.len()` and
        // `i * 3 <= i * 4`, with all 64 source bytes loaded into registers
        // before storing 48 output bytes.
        unsafe {
            let c255_16 = vdupq_n_u8(255);
            let c255_8 = vdup_n_u8(255);
            let c127_16 = vdupq_n_u16(127);
            let c1_16 = vdupq_n_u16(1);
            while i + 16 <= pixel_count {
                let px = vld4q_u8(ptr.add(i * 4));
                let inv_a = vsubq_u8(c255_16, px.3);
                let out = uint8x16x3_t(
                    neon_composite_u8x16(px.0, px.3, inv_a, c255_8, c127_16, c1_16),
                    neon_composite_u8x16(px.1, px.3, inv_a, c255_8, c127_16, c1_16),
                    neon_composite_u8x16(px.2, px.3, inv_a, c255_8, c127_16, c1_16),
                );
                vst3q_u8(ptr.add(i * 3), out);
                i += 16;
            }
        }
    }
    while i < pixel_count {
        let src = i * 4;
        let dst = i * 3;
        let r = raw[src];
        let g = raw[src + 1];
        let b = raw[src + 2];
        let a = raw[src + 3];
        if a == 255 {
            raw[dst] = r;
            raw[dst + 1] = g;
            raw[dst + 2] = b;
        } else if a == 0 {
            raw[dst] = 255;
            raw[dst + 1] = 255;
            raw[dst + 2] = 255;
        } else {
            raw[dst] = composite_channel_over_white(r, a);
            raw[dst + 1] = composite_channel_over_white(g, a);
            raw[dst + 2] = composite_channel_over_white(b, a);
        }
        i += 1;
    }
}

#[inline]
pub(crate) fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes([
        *bytes.get(offset)?,
        *bytes.get(offset + 1)?,
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn division_free_composite_matches_exact_division_for_all_pairs() {
        for v in 0..=255u8 {
            for a in 0..=255u8 {
                let expected =
                    ((u32::from(v) * u32::from(a) + 255 * u32::from(255 - a) + 127) / 255) as u8;
                assert_eq!(composite_channel_over_white(v, a), expected, "v={v} a={a}");
            }
        }
    }

    #[test]
    fn vector_composite_matches_scalar_across_tail_lengths() {
        for pixels in [0usize, 1, 7, 15, 16, 17, 33, 64] {
            let src: Vec<u8> = (0..pixels * 4)
                .map(|i| ((i.wrapping_mul(73) ^ (i >> 2)) & 0xFF) as u8)
                .collect();
            let mut expected = vec![0u8; pixels * 3];
            for (s, d) in src.chunks_exact(4).zip(expected.chunks_exact_mut(3)) {
                d[0] = composite_channel_over_white(s[2], s[3]);
                d[1] = composite_channel_over_white(s[1], s[3]);
                d[2] = composite_channel_over_white(s[0], s[3]);
            }
            let mut actual = vec![0u8; pixels * 3];
            composite_4bpp_row_over_white(&src, &mut actual, 2, 1, 0, 3);
            assert_eq!(actual, expected, "4bpp pixels={pixels}");

            let mut in_place = src.clone();
            let mut expected_rgba = vec![0u8; pixels * 3];
            for (s, d) in src.chunks_exact(4).zip(expected_rgba.chunks_exact_mut(3)) {
                d[0] = composite_channel_over_white(s[0], s[3]);
                d[1] = composite_channel_over_white(s[1], s[3]);
                d[2] = composite_channel_over_white(s[2], s[3]);
            }
            composite_rgba_in_place_over_white(&mut in_place, pixels);
            in_place.truncate(pixels * 3);
            assert_eq!(in_place, expected_rgba, "rgba in-place pixels={pixels}");
        }
    }

    #[test]
    fn is_rgb_data_grayscale_handles_tails_and_single_byte_mismatches() {
        for pixels in [0usize, 1, 3, 4, 5, 15, 16, 17, 31, 32, 33, 49] {
            let mut buf = vec![0u8; pixels * 3];
            for (i, px) in buf.chunks_exact_mut(3).enumerate() {
                let v = (i * 19) as u8;
                px[0] = v;
                px[1] = v;
                px[2] = v;
            }
            assert!(is_rgb_data_grayscale(&buf, pixels), "gray pixels={pixels}");
            for mismatch in 0..pixels {
                let mut mutated = buf.clone();
                mutated[mismatch * 3 + 2] ^= 1;
                assert!(
                    !is_rgb_data_grayscale(&mutated, pixels),
                    "pixels={pixels} mismatch={mismatch}"
                );
            }
        }
    }
}
