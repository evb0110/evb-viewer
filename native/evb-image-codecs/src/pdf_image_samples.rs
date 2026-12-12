//! The decoded samples of a PDF image stream, as a scan raster needs them:
//! the full-resolution plane, before the PDF Decode map, with the codec's own
//! polarity turned into PDF sample polarity.
//!
//! Each entry returns `Ok(None)` for a valid variant it does not decode (the
//! caller then draws the page with its general renderer) and an error for
//! data that is not decodable.

use std::io::Cursor;

use hayro_jpeg2000::{DecodeSettings, Image};
use zune_jpeg::{
    zune_core::{colorspace::ColorSpace, options::DecoderOptions},
    JpegDecoder,
};

use crate::Result;

/// A decoded plane: 8-bit interleaved gray or RGB, or MSB-first one-bit rows
/// padded to whole bytes, in PDF sample polarity (one is white for one-bit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSamples {
    pub width: u32,
    pub height: u32,
    pub components: u8,
    pub bits_per_component: u8,
    pub data: Vec<u8>,
    /// Whether these are the samples Poppler decodes from the stream, not a
    /// near decoder's.
    pub matches_poppler: bool,
}

fn admit(width: u32, height: u32, components: u8, max_pixels: u64) -> Result<()> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > max_pixels {
        return Err(format!("image of {width}x{height} exceeds the decode budget").into());
    }
    if components == 0 {
        return Err("image has no components".into());
    }
    Ok(())
}

/// An 8-bit gray or three-component JPEG at full resolution, with the
/// stream's default color transform, as libjpeg decodes it where it is linked.
pub fn decode_dct(
    bytes: &[u8],
    width: u32,
    height: u32,
    components: u8,
    max_pixels: u64,
) -> Result<Option<DecodedSamples>> {
    #[cfg(target_arch = "wasm32")]
    {
        if !matches!(components, 1 | 3) {
            return Ok(None);
        }
        admit(width, height, components, max_pixels)?;
        let data = c_decoders::decode_jpeg(bytes, width, height, components)?;
        Ok(data.map(|data| DecodedSamples {
            width,
            height,
            components,
            bits_per_component: 8,
            data,
            matches_poppler: true,
        }))
    }
    #[cfg(not(target_arch = "wasm32"))]
    decode_dct_rust(bytes, width, height, components, max_pixels)
}

/// Returns the Adobe APP14 `ColorTransform` code if the JPEG header carries an
/// Adobe APP14 marker before the start of scan. Per ISO 32000-1 Table 13, an
/// Adobe APP14 marker overrides the PDF `DCTDecode` `/ColorTransform` value.
pub fn jpeg_adobe_app14_color_transform(bytes: &[u8]) -> Option<u8> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut index = 2;
    let mut transform = None;
    while index < bytes.len() {
        if bytes[index] != 0xFF {
            return transform;
        }
        while index < bytes.len() && bytes[index] == 0xFF {
            index += 1;
        }
        if index >= bytes.len() {
            return transform;
        }
        let marker = bytes[index];
        index += 1;
        match marker {
            // Stuffed byte or start of scan / end of image.
            0x00 | 0xD9 | 0xDA => return transform,
            // Standalone markers with no length field (TEM, RST0..RST7, SOI).
            0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        if index + 2 > bytes.len() {
            return transform;
        }
        let segment_len = usize::from(u16::from_be_bytes([bytes[index], bytes[index + 1]]));
        if segment_len < 2 || index + segment_len > bytes.len() {
            return transform;
        }
        let payload = &bytes[index + 2..index + segment_len];
        if marker == 0xEE && payload.len() >= 12 && &payload[..5] == b"Adobe" {
            transform = Some(payload[11]);
        }
        index += segment_len;
    }
    transform
}

/// [`decode_dct`] through zune-jpeg.
pub fn decode_dct_rust(
    bytes: &[u8],
    width: u32,
    height: u32,
    components: u8,
    max_pixels: u64,
) -> Result<Option<DecodedSamples>> {
    decode_dct_rust_with_color_transform(bytes, width, height, components, None, max_pixels)
}

/// [`decode_dct`] through zune-jpeg, honoring an optional PDF `/ColorTransform`
/// parameter per ISO 32000-1 Table 13 when no Adobe APP14 marker overrides it.
pub fn decode_dct_rust_with_color_transform(
    bytes: &[u8],
    width: u32,
    height: u32,
    components: u8,
    color_transform: Option<i64>,
    max_pixels: u64,
) -> Result<Option<DecodedSamples>> {
    let default_out = match components {
        1 => ColorSpace::Luma,
        3 => ColorSpace::RGB,
        _ => return Ok(None),
    };
    admit(width, height, components, max_pixels)?;
    let base_options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(width as usize)
        .set_max_height(height as usize);
    let mut decoder = JpegDecoder::new_with_options(
        Cursor::new(bytes),
        base_options.jpeg_set_out_colorspace(default_out),
    );
    let out_color_space = if components == 3 {
        // JPEG libraries prefer JFIF when both markers are present. In a PDF
        // an Adobe transform of zero must still return the raw components.
        let transform = jpeg_adobe_app14_color_transform(bytes)
            .map(i64::from)
            .or(color_transform);
        match transform {
            None => default_out,
            Some(0) => {
                decoder
                    .decode_headers()
                    .map_err(|error| format!("JPEG image is not decodable: {error}"))?;
                match decoder.input_colorspace() {
                    // Matching output to input skips zune-jpeg's YCbCr -> RGB
                    // conversion and yields the raw decoded components.
                    Some(input @ (ColorSpace::YCbCr | ColorSpace::RGB)) => input,
                    _ => return Ok(None),
                }
            }
            Some(1) => {
                decoder
                    .decode_headers()
                    .map_err(|error| format!("JPEG image is not decodable: {error}"))?;
                match decoder.input_colorspace() {
                    Some(ColorSpace::YCbCr) => ColorSpace::RGB,
                    // zune-jpeg cannot force YCbCr -> RGB when it classified
                    // the stream as RGB (e.g. 'R','G','B' component IDs).
                    _ => return Ok(None),
                }
            }
            Some(_) => return Ok(None),
        }
    } else {
        default_out
    };
    if out_color_space != default_out {
        decoder.set_options(base_options.jpeg_set_out_colorspace(out_color_space));
    }
    let data = decoder
        .decode()
        .map_err(|error| format!("JPEG image is not decodable: {error}"))?;
    if decoder.dimensions() != Some((width as usize, height as usize))
        || data.len() != width as usize * height as usize * usize::from(components)
    {
        return Err("decoded JPEG does not match its image dictionary".into());
    }
    Ok(Some(DecodedSamples {
        width,
        height,
        components,
        bits_per_component: 8,
        data,
        matches_poppler: false,
    }))
}

/// The C decoders the browser engines link (`build.rs`): libjpeg-turbo
/// through `src/jpeg_wasm/evb_jpeg.c` and OpenJPEG through
/// `src/jpx_wasm/evb_jpx.c`. Both allocate through [`Allocator`]; a fatal
/// libjpeg error traps, and the browser then discards the engine.
#[cfg(target_arch = "wasm32")]
mod c_decoders {
    use std::alloc::{alloc, dealloc, realloc, Layout};

    /// The callbacks each adapter allocates through. The libjpeg adapter
    /// declares the first two fields only.
    #[repr(C)]
    struct Allocator {
        allocate: extern "C" fn(usize) -> *mut u8,
        release: extern "C" fn(*mut u8),
        reallocate: extern "C" fn(*mut u8, usize) -> *mut u8,
    }

    const ALLOCATOR: Allocator = Allocator {
        allocate,
        release,
        reallocate,
    };

    extern "C" {
        fn evb_jpeg_decode(
            allocator: *const Allocator,
            input: *const u8,
            length: usize,
            width: u32,
            height: u32,
            components: u32,
            pixels: *mut u8,
        ) -> i32;
        fn evb_jpx_decode(
            allocator: *const Allocator,
            input: *const u8,
            length: usize,
            width: u32,
            height: u32,
            components: u32,
            pixels: *mut u8,
        ) -> i32;
    }

    /// Each C block keeps its size in a 32-byte prefix, so `release` and
    /// `reallocate` can rebuild its layout; blocks are 32-byte aligned, as
    /// OpenJPEG's aligned allocations require.
    const PREFIX: usize = 32;

    fn layout(size: usize) -> Option<Layout> {
        size.checked_add(PREFIX)
            .and_then(|size| Layout::from_size_align(size, PREFIX).ok())
    }

    extern "C" fn allocate(size: usize) -> *mut u8 {
        let Some(layout) = layout(size) else {
            return std::ptr::null_mut();
        };
        // SAFETY: the layout has a nonzero size; the prefix holds the
        // requested size and the caller receives the bytes after it.
        unsafe {
            let block = alloc(layout);
            if block.is_null() {
                return block;
            }
            block.cast::<usize>().write(size);
            block.add(PREFIX)
        }
    }

    extern "C" fn release(pointer: *mut u8) {
        // SAFETY: `pointer` came from `allocate` or `reallocate`, which wrote
        // its size into the prefix the layout below is rebuilt from.
        unsafe {
            let block = pointer.sub(PREFIX);
            let size = block.cast::<usize>().read();
            dealloc(block, layout(size).expect("allocated layout"));
        }
    }

    /// A null `pointer` allocates; a failed growth leaves the block intact.
    extern "C" fn reallocate(pointer: *mut u8, size: usize) -> *mut u8 {
        if pointer.is_null() {
            return allocate(size);
        }
        let Some(grown) = layout(size) else {
            return std::ptr::null_mut();
        };
        // SAFETY: `pointer` came from `allocate` or `reallocate`; its prefix
        // holds the size its current layout was built from.
        unsafe {
            let block = pointer.sub(PREFIX);
            let current = layout(block.cast::<usize>().read()).expect("allocated layout");
            let moved = realloc(block, current, grown.size());
            if moved.is_null() {
                return moved;
            }
            moved.cast::<usize>().write(size);
            moved.add(PREFIX)
        }
    }

    fn output_len(width: u32, height: u32, components: u8) -> crate::Result<usize> {
        (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(usize::from(components)))
            .ok_or_else(|| "image size overflows".into())
    }

    fn output_zeroed(width: u32, height: u32, components: u8) -> crate::Result<Vec<u8>> {
        let length = output_len(width, height, components)?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(length)
            .map_err(|_| "image exceeds available memory")?;
        pixels.resize(length, 0);
        Ok(pixels)
    }

    fn output_uninit(width: u32, height: u32, components: u8) -> crate::Result<(Vec<u8>, usize)> {
        let length = output_len(width, height, components)?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(length)
            .map_err(|_| "image exceeds available memory")?;
        Ok((pixels, length))
    }

    pub(super) fn decode_jpeg(
        bytes: &[u8],
        width: u32,
        height: u32,
        components: u8,
    ) -> crate::Result<Option<Vec<u8>>> {
        // Must stay zero-initialized because a truncated JPEG stream leaves
        // unread trailing scanlines untouched in `pixels`.
        let mut pixels = output_zeroed(width, height, components)?;
        // SAFETY: the input and the output buffer outlive the call, the
        // output holds width * height * components bytes, and the adapter
        // allocates only through the allocator, releasing all it took.
        let status = unsafe {
            evb_jpeg_decode(
                &ALLOCATOR,
                bytes.as_ptr(),
                bytes.len(),
                width,
                height,
                u32::from(components),
                pixels.as_mut_ptr(),
            )
        };
        match status {
            0 => Ok(Some(pixels)),
            1 => Err("JPEG image does not match its image dictionary".into()),
            _ => Ok(None),
        }
    }

    pub(super) fn decode_jpx(
        bytes: &[u8],
        width: u32,
        height: u32,
        components: u8,
    ) -> crate::Result<Option<Vec<u8>>> {
        // Avoid zero-filling up to 48 MiB before OpenJPEG decodes: `evb_jpx_decode`
        // never reads from `pixels` and writes every byte `0..length` before returning 0.
        let (mut pixels, length) = output_uninit(width, height, components)?;
        // SAFETY: `pixels` has spare capacity for `length = width * height * components`
        // bytes, outlives the call, and `evb_jpx_decode` initializes all `length` bytes
        // whenever it returns `0`.
        let status = unsafe {
            evb_jpx_decode(
                &ALLOCATOR,
                bytes.as_ptr(),
                bytes.len(),
                width,
                height,
                u32::from(components),
                pixels.as_mut_ptr(),
            )
        };
        match status {
            0 => {
                // SAFETY: `evb_jpx_decode` returned 0 after writing every pixel byte.
                unsafe {
                    pixels.set_len(length);
                }
                Ok(Some(pixels))
            }
            2 => Ok(None),
            3 => Err("JPEG 2000 image does not match its image dictionary".into()),
            _ => Err("JPEG 2000 image is not decodable".into()),
        }
    }
}

/// An 8-bit gray or RGB JPEG 2000 image without alpha, with `components`
/// components. The browser engines decode it with OpenJPEG, as Poppler does,
/// and other variants with hayro; native builds decode with hayro.
pub fn decode_jpx(
    bytes: &[u8],
    width: u32,
    height: u32,
    components: u8,
    max_pixels: u64,
) -> Result<Option<DecodedSamples>> {
    if !matches!(components, 1 | 3) {
        return Ok(None);
    }
    admit(width, height, components, max_pixels)?;
    #[cfg(target_arch = "wasm32")]
    if let Some(data) = c_decoders::decode_jpx(bytes, width, height, components)? {
        return Ok(Some(DecodedSamples {
            width,
            height,
            components,
            bits_per_component: 8,
            data,
            matches_poppler: true,
        }));
    }
    let image = Image::new(bytes, &DecodeSettings::default())
        .map_err(|error| format!("JPEG 2000 image is not decodable: {error}"))?;
    if image.has_alpha()
        || image.original_bit_depth() != 8
        || image.color_space().num_channels() != components
    {
        return Ok(None);
    }
    if (image.width(), image.height()) != (width, height) {
        return Err("JPEG 2000 image does not match its image dictionary".into());
    }
    let data = image
        .decode()
        .map_err(|error| format!("JPEG 2000 image is not decodable: {error}"))?;
    Ok(Some(DecodedSamples {
        width,
        height,
        components,
        bits_per_component: 8,
        data,
        matches_poppler: false,
    }))
}

/// A Group 4 (K < 0) fax image. The decoder marks black runs; PDF samples
/// are black zero unless `/BlackIs1` is true.
pub fn decode_ccitt_g4(
    bytes: &[u8],
    columns: u32,
    rows: u32,
    black_is_1: bool,
    max_pixels: u64,
) -> Result<DecodedSamples> {
    admit(columns, rows, 1, max_pixels)?;
    let stride = (columns as usize).div_ceil(8);
    let mut data = vec![0u8; stride * rows as usize];
    crate::ccitt::decode_g4_rows(
        bytes.iter().map(|&byte| Ok(byte)),
        columns,
        stride,
        &mut data,
    )?;
    if !black_is_1 {
        invert_rows(&mut data, columns, stride);
    }
    Ok(DecodedSamples {
        width: columns,
        height: rows,
        components: 1,
        bits_per_component: 1,
        data,
        matches_poppler: true,
    })
}

/// A JBIG2 generic-region stream without globals. Its bitmap marks black
/// with one; PDF samples are black zero.
pub fn decode_jbig2_generic(
    bytes: &[u8],
    width: u32,
    height: u32,
    max_pixels: u64,
) -> Result<DecodedSamples> {
    admit(width, height, 1, max_pixels)?;
    let decoded =
        jbig2_codec::decode_pdf_generic_source(bytes, jbig2_codec::DecodeLimits::new(max_pixels))
            .map_err(|error| format!("JBIG2 image is not decodable: {error}"))?;
    if (decoded.width, decoded.height) != (width, height) {
        return Err("JBIG2 image does not match its image dictionary".into());
    }
    let stride = (width as usize).div_ceil(8);
    let mut data = decoded.rows;
    if data.len() != stride * height as usize {
        return Err("JBIG2 bitmap rows do not match its size".into());
    }
    invert_rows(&mut data, width, stride);
    Ok(DecodedSamples {
        width,
        height,
        components: 1,
        bits_per_component: 1,
        data,
        matches_poppler: true,
    })
}

/// Inverts each row's pixel bits, leaving its padding bits zero.
fn invert_rows(data: &mut [u8], width: u32, stride: usize) {
    let tail_bits = (width % 8) as u8;
    let tail_mask = if tail_bits == 0 {
        0xFF
    } else {
        0xFFu8 << (8 - tail_bits)
    };
    for row in data.chunks_exact_mut(stride) {
        for byte in row.iter_mut() {
            *byte = !*byte;
        }
        if let Some(last) = row.last_mut() {
            *last &= tail_mask;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverts_pixel_bits_and_keeps_row_padding_clear() {
        // Two rows of 10 pixels: 2 bytes each, 6 padding bits per row.
        let mut rows = vec![0b1010_0000, 0b0100_0000, 0xFF, 0b1100_0000];
        invert_rows(&mut rows, 10, 2);
        assert_eq!(rows, vec![0b0101_1111, 0b1000_0000, 0x00, 0b0000_0000]);
    }

    fn encode_solid_red_jpeg() -> Vec<u8> {
        let mut encoded = Vec::new();
        let encoder = jpeg_encoder::Encoder::new(&mut encoded, 95);
        let pixels = [255u8, 0, 0].repeat(16 * 16);
        encoder
            .encode(&pixels, 16, 16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        encoded
    }

    fn with_adobe_app14(jpeg: &[u8], transform: u8) -> Vec<u8> {
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        let mut out = Vec::with_capacity(jpeg.len() + 16);
        out.extend_from_slice(&jpeg[..2]);
        // APP14 marker: FF EE, length 14 (00 0E), "Adobe", version 100, flags0 0, flags1 0, transform.
        out.extend_from_slice(&[
            0xFF, 0xEE, 0x00, 0x0E, b'A', b'd', b'o', b'b', b'e', 0x00, 0x64, 0x00, 0x00, 0x00,
            0x00, transform,
        ]);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn parses_adobe_app14_color_transform_before_sos_only() {
        let jfif = encode_solid_red_jpeg();
        assert_eq!(jpeg_adobe_app14_color_transform(&jfif), None);
        assert_eq!(
            jpeg_adobe_app14_color_transform(&with_adobe_app14(&jfif, 0)),
            Some(0)
        );
        assert_eq!(
            jpeg_adobe_app14_color_transform(&with_adobe_app14(&jfif, 1)),
            Some(1)
        );
        // Bytes matching APP14 after SOS must be ignored.
        let mut trailing = jfif;
        trailing.extend_from_slice(&[
            0xFF, 0xEE, 0x00, 0x0E, b'A', b'd', b'o', b'b', b'e', 0x00, 0x64, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ]);
        assert_eq!(jpeg_adobe_app14_color_transform(&trailing), None);
    }

    #[test]
    fn honors_pdf_color_transform_and_adobe_app14_precedence() {
        let jfif_red = encode_solid_red_jpeg();

        // Without APP14: ColorTransform 1 converts YCbCr -> RGB (red).
        let ct1 = decode_dct_rust_with_color_transform(&jfif_red, 16, 16, 3, Some(1), 1 << 20)
            .unwrap()
            .unwrap();
        assert!(!ct1.matches_poppler);
        let px1 = &ct1.data[..3];
        assert!(px1[0] > 240 && px1[1] < 10 && px1[2] < 10, "got {px1:?}");

        // Without APP14: ColorTransform 0 skips YCbCr -> RGB (raw YCbCr ~= (76, 85, 255)).
        let ct0 = decode_dct_rust_with_color_transform(&jfif_red, 16, 16, 3, Some(0), 1 << 20)
            .unwrap()
            .unwrap();
        assert!(!ct0.matches_poppler);
        let px0 = &ct0.data[..3];
        assert!(
            (70..=82).contains(&px0[0]) && (79..=91).contains(&px0[1]) && px0[2] > 245,
            "expected raw YCbCr components, got {px0:?}"
        );

        // With APP14 transform=1: APP14 overrides PDF ColorTransform 0 -> red.
        let app14_ycbcr = with_adobe_app14(&jfif_red, 1);
        let overridden_ycbcr =
            decode_dct_rust_with_color_transform(&app14_ycbcr, 16, 16, 3, Some(0), 1 << 20)
                .unwrap()
                .unwrap();
        let px_ov1 = &overridden_ycbcr.data[..3];
        assert!(
            px_ov1[0] > 240 && px_ov1[1] < 10 && px_ov1[2] < 10,
            "APP14=1 must override ColorTransform 0, got {px_ov1:?}"
        );

        // With APP14 transform=0: APP14 overrides PDF ColorTransform 1 -> raw components.
        let app14_rgb = with_adobe_app14(&jfif_red, 0);
        let overridden_rgb =
            decode_dct_rust_with_color_transform(&app14_rgb, 16, 16, 3, Some(1), 1 << 20)
                .unwrap()
                .unwrap();
        let px_ov0 = &overridden_rgb.data[..3];
        assert!(
            (70..=82).contains(&px_ov0[0]) && (79..=91).contains(&px_ov0[1]) && px_ov0[2] > 245,
            "APP14=0 must override ColorTransform 1, got {px_ov0:?}"
        );

        // Invalid ColorTransform without APP14 falls back cleanly.
        assert_eq!(
            decode_dct_rust_with_color_transform(&jfif_red, 16, 16, 3, Some(2), 1 << 20).unwrap(),
            None
        );
    }

    #[test]
    fn adobe_app14_parser_handles_eof_standalone_markers_and_malformed_segments() {
        const APP14_TRANSFORM_1: [u8; 16] = [
            0xFF, 0xEE, 0x00, 0x0E, b'A', b'd', b'o', b'b', b'e', 0x00, 0x64, 0x00, 0x00, 0x00,
            0x00, 0x01,
        ];
        const JFIF_APP0: [u8; 18] = [
            0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x01, 0x01, 0x2C,
            0x01, 0x2C, 0x00, 0x00,
        ];
        const SOS_LEN_8: [u8; 10] = [0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00];

        let concat = |parts: &[&[u8]]| -> Vec<u8> {
            let mut out = Vec::new();
            for part in parts {
                out.extend_from_slice(part);
            }
            out
        };

        let cases: &[(&str, Vec<u8>, Option<u8>)] = &[
            (
                "app14 ending at EOF",
                concat(&[&[0xFF, 0xD8], &APP14_TRANSFORM_1]),
                Some(1),
            ),
            (
                "after empty COM",
                concat(&[&[0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x02], &APP14_TRANSFORM_1]),
                Some(1),
            ),
            (
                "after standalone TEM",
                concat(&[&[0xFF, 0xD8, 0xFF, 0x01], &APP14_TRANSFORM_1]),
                Some(1),
            ),
            (
                "after length-16 JFIF APP0",
                concat(&[&[0xFF, 0xD8], &JFIF_APP0, &APP14_TRANSFORM_1]),
                Some(1),
            ),
            ("empty input", vec![], None),
            ("lone FF", vec![0xFF], None),
            (
                "wrong SOI byte 0",
                concat(&[&[0x00, 0xD8], &APP14_TRANSFORM_1]),
                None,
            ),
            (
                "wrong SOI byte 1",
                concat(&[&[0xFF, 0x00], &APP14_TRANSFORM_1]),
                None,
            ),
            ("trailing FF fill", vec![0xFF, 0xD8, 0xFF, 0xFF], None),
            (
                "lone segment length byte",
                vec![0xFF, 0xD8, 0xFF, 0xEE, 0x00],
                None,
            ),
            (
                "truncated APP14 declaring length 14",
                vec![
                    0xFF, 0xD8, 0xFF, 0xEE, 0x00, 0x0E, b'A', b'd', b'o', b'b', b'e',
                ],
                None,
            ),
            (
                "empty APP14 length 2",
                vec![0xFF, 0xD8, 0xFF, 0xEE, 0x00, 0x02],
                None,
            ),
            (
                "non-Adobe 12-byte APP14",
                vec![
                    0xFF, 0xD8, 0xFF, 0xEE, 0x00, 0x0E, b'O', b't', b'h', b'e', b'r', 0, 0, 0, 0,
                    0, 0, 1,
                ],
                None,
            ),
            (
                "COM carrying Adobe payload",
                vec![
                    0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x0E, b'A', b'd', b'o', b'b', b'e', 0x00, 0x64,
                    0x00, 0x00, 0x00, 0x00, 0x01,
                ],
                None,
            ),
            (
                "short COM segment",
                vec![0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x03, 0x00],
                None,
            ),
            (
                "APP14 after length-8 SOS",
                concat(&[&[0xFF, 0xD8], &SOS_LEN_8, &APP14_TRANSFORM_1]),
                None,
            ),
        ];

        for (label, bytes, expected) in cases {
            assert_eq!(
                jpeg_adobe_app14_color_transform(bytes),
                *expected,
                "case: {label}"
            );
        }
    }

    #[test]
    fn decode_dct_rust_enforces_admission_budget_and_decodes_grayscale_and_overflow_mismatch() {
        let (gray_jpeg, color_space) =
            crate::jpeg::encode_pixels_as_jpeg(&[128u8; 24], 8, 3, 1, 95).unwrap();
        assert_eq!(color_space, "DeviceGray");

        // Exact pixel budget 24 succeeds for 8x3 grayscale.
        let decoded = decode_dct_rust(&gray_jpeg, 8, 3, 1, 24).unwrap().unwrap();
        assert_eq!(decoded.width, 8);
        assert_eq!(decoded.height, 3);
        assert_eq!(decoded.components, 1);
        assert_eq!(decoded.bits_per_component, 8);
        assert_eq!(decoded.data, vec![128u8; 24]);
        assert!(!decoded.matches_poppler);

        // One pixel below budget and either axis zero fail at admission even on empty input.
        for (width, height, max_pixels) in [(8, 3, 23), (0, 3, 24), (8, 0, 24)] {
            let err = decode_dct_rust(&[], width, height, 1, max_pixels).unwrap_err();
            assert!(
                err.to_string().contains("exceeds the decode budget"),
                "{width}x{height} limit {max_pixels}: {err}"
            );
        }

        // Declared 9x3 dictionary mismatches decoded 8x3 image.
        let mismatch = decode_dct_rust(&gray_jpeg, 9, 3, 1, 100).unwrap_err();
        assert!(
            mismatch
                .to_string()
                .contains("does not match its image dictionary"),
            "{mismatch}"
        );

        // Dimension mismatch must short-circuit before multiplying u32::MAX * u32::MAX * 3.
        let rgb_jpeg = encode_solid_red_jpeg();
        let overflow_mismatch =
            decode_dct_rust(&rgb_jpeg, u32::MAX, u32::MAX, 3, u64::MAX).unwrap_err();
        assert!(
            overflow_mismatch
                .to_string()
                .contains("does not match its image dictionary"),
            "{overflow_mismatch}"
        );
    }

    #[test]
    fn decode_jpx_gates_alpha_high_bit_depth_and_channel_mismatch() {
        fn decode_hex(hex: &str) -> Vec<u8> {
            hex.as_bytes()
                .chunks_exact(2)
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                .collect()
        }

        // 1x1 8-bit grayscale (sample 255) encoded with opj_compress -n 1.
        const GRAY8_HEX: &str = concat!(
            "0000000c6a5020200d0a870a00000014667479706a703220000000006a703220",
            "0000002d6a703268000000166968647200000001000000010001070700000000",
            "000f636f6c7201000000000011000000846a703263ff4fff510029000000000001",
            "000000010000000000000000000000010000000100000000000000000001070101",
            "ff52000c00000001000004040001ff5c00044040ff640025000143726561746564",
            "206279204f70656e4a5045472076657273696f6e20322e352e34ff90000a000000",
            "0000120001ff93cfb40400ffd9",
        );
        // 1x1 8-bit RGB (sample [16, 32, 48]) encoded with opj_compress -n 1.
        const RGB8_HEX: &str = concat!(
            "0000000c6a5020200d0a870a00000014667479706a703220000000006a703220",
            "0000002d6a703268000000166968647200000001000000010003070700000000",
            "000f636f6c7201000000000010000000926a703263ff4fff51002f0000000000",
            "01000000010000000000000000000000010000000100000000000000000003",
            "070101070101070101ff52000c00000001010004040001ff5c00044040ff6400",
            "25000143726561746564206279204f70656e4a5045472076657273696f6e2032",
            "2e352e34ff90000a00000000001a0001ff93cfb40408c3e70204c3e70207ffd9",
        );
        // 1x1 lossless 12-bit opaque grayscale (sample 0x0800) encoded with opj_compress -n 1.
        const GRAY12_HEX: &str = concat!(
            "0000000c6a5020200d0a870a00000014667479706a703220000000006a703220",
            "0000002d6a7032680000001669686472000000010000000100010b0700000000",
            "000f636f6c7201000000000011000000816a703263ff4fff510029000000000001",
            "0000000100000000000000000000000100000001000000000000000000010b0101",
            "ff52000c00000001000004040001ff5c00044060ff640025000143726561746564",
            "206279204f70656e4a5045472076657273696f6e20322e352e34ff90000a000000",
            "00000f0001ff9380ffd9",
        );
        // 1x1 lossless 8-bit grayscale + alpha (gray 0x80, alpha 0x40, cdef opacity) via opj_compress -n 1.
        const GRAY_ALPHA8_HEX: &str = concat!(
            "0000000c6a5020200d0a870a00000014667479706a703220000000006a703220",
            "000000436a703268000000166968647200000001000000010002070700000000",
            "000f636f6c72010000000000110000001663646566000200000000000100010001",
            "0000000000886a703263ff4fff51002c0000000000010000000100000000000000",
            "00000000010000000100000000000000000002070101070101ff52000c00000001",
            "000004040001ff5c00044040ff640025000143726561746564206279204f70656e",
            "4a5045472076657273696f6e20322e352e34ff90000a0000000000130001ff9380",
            "cfb40407ffd9",
        );

        let gray8 = decode_hex(GRAY8_HEX);
        let rgb8 = decode_hex(RGB8_HEX);
        let gray12 = decode_hex(GRAY12_HEX);
        let gray_alpha8 = decode_hex(GRAY_ALPHA8_HEX);

        assert_eq!(
            decode_jpx(&gray8, 1, 1, 1, 16).unwrap(),
            Some(DecodedSamples {
                width: 1,
                height: 1,
                components: 1,
                bits_per_component: 8,
                data: vec![255],
                matches_poppler: false,
            })
        );
        assert_eq!(
            decode_jpx(&rgb8, 1, 1, 3, 16).unwrap(),
            Some(DecodedSamples {
                width: 1,
                height: 1,
                components: 3,
                bits_per_component: 8,
                data: vec![16, 32, 48],
                matches_poppler: false,
            })
        );

        // Unsupported component count (2), channel mismatch (1-ch gray declared as 3-ch RGB),
        // 12-bit precision, and alpha channel each yield Ok(None).
        assert_eq!(decode_jpx(&gray8, 1, 1, 2, 16).unwrap(), None);
        assert_eq!(decode_jpx(&gray8, 1, 1, 3, 16).unwrap(), None);
        assert_eq!(decode_jpx(&gray12, 1, 1, 1, 16).unwrap(), None);
        assert_eq!(decode_jpx(&gray_alpha8, 1, 1, 1, 16).unwrap(), None);

        // Declared dimension mismatch returns a dictionary error.
        let mismatch = decode_jpx(&gray8, 2, 1, 1, 16).unwrap_err();
        assert!(
            mismatch
                .to_string()
                .contains("does not match its image dictionary"),
            "{mismatch}"
        );
    }

    #[test]
    fn decode_jbig2_generic_round_trips_checkerboard_and_rejects_mismatches() {
        // 16x24 checkerboard in JBIG2 polarity (1 = black): even rows AA 55, odd rows 55 AA.
        const JBIG2_ROWS: [u8; 48] = [
            0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55,
            0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA,
            0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55,
            0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA,
        ];
        // Expected PDF sample polarity (0 = black, 1 = white): bitwise inverse of every byte.
        const EXPECTED_PDF_SAMPLES: [u8; 48] = [
            0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA,
            0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55,
            0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55, 0x55, 0xAA,
            0xAA, 0x55, 0x55, 0xAA, 0xAA, 0x55,
        ];

        let encoded = jbig2_codec::encode_pdf_generic(jbig2_codec::Bilevel {
            width: 16,
            height: 24,
            rows: &JBIG2_ROWS,
        })
        .unwrap();

        let decoded = decode_jbig2_generic(&encoded, 16, 24, 384).unwrap();
        assert_eq!(decoded.width, 16);
        assert_eq!(decoded.height, 24);
        assert_eq!(decoded.components, 1);
        assert_eq!(decoded.bits_per_component, 1);
        assert!(decoded.matches_poppler);
        assert_eq!(decoded.data.as_slice(), &EXPECTED_PDF_SAMPLES);

        // One pixel below budget fails admission.
        let budget_err = decode_jbig2_generic(&encoded, 16, 24, 383).unwrap_err();
        assert!(
            budget_err.to_string().contains("exceeds the decode budget"),
            "{budget_err}"
        );

        // 1-px width or height mismatch against the image dictionary fails.
        for (width, height) in [(15, 24), (16, 23)] {
            let err = decode_jbig2_generic(&encoded, width, height, 384).unwrap_err();
            assert!(
                err.to_string()
                    .contains("does not match its image dictionary"),
                "{width}x{height}: {err}"
            );
        }

        // Truncated JBIG2 payload (short rows / missing terminator) fails decoding.
        let short_err =
            decode_jbig2_generic(&encoded[..encoded.len() - 4], 16, 24, 384).unwrap_err();
        assert!(
            short_err
                .to_string()
                .contains("JBIG2 image is not decodable"),
            "{short_err}"
        );
    }
}
