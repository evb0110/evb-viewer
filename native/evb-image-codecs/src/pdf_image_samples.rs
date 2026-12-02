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
    let out_color_space = if components == 3 && jpeg_adobe_app14_color_transform(bytes).is_none() {
        match color_transform {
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

    fn output(width: u32, height: u32, components: u8) -> crate::Result<Vec<u8>> {
        let length = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(usize::from(components)))
            .ok_or("image size overflows")?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(length)
            .map_err(|_| "image exceeds available memory")?;
        pixels.resize(length, 0);
        Ok(pixels)
    }

    pub(super) fn decode_jpeg(
        bytes: &[u8],
        width: u32,
        height: u32,
        components: u8,
    ) -> crate::Result<Option<Vec<u8>>> {
        let mut pixels = output(width, height, components)?;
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
        let mut pixels = output(width, height, components)?;
        // SAFETY: as for `decode_jpeg`.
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
            0 => Ok(Some(pixels)),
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
}
