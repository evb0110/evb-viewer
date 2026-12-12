//! Pure-Rust GIF decoder using the `gif` crate, compositing the first frame
//! onto white with upfront pixel-limit validation.

use std::{io::Cursor, num::NonZeroU64};

use crate::{assert_pixel_limit, DecodedRaster, Result};

/// Extra byte allowance above the 1 Bpp indexed frame buffer for GIF extension
/// blocks and decoder scratch inside the `gif` crate's `MemoryLimit`.
pub const GIF_DECODER_OVERHEAD_BYTES: usize = 1024 * 1024;

/// Reads the logical screen dimensions from a GIF header without decoding frames.
pub fn read_gif_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    if bytes.len() < 10 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return Err("Invalid GIF signature".into());
    }
    let width = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let height = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    if width == 0 || height == 0 {
        return Err("Invalid GIF dimensions".into());
    }
    Ok((width, height))
}

/// Decodes the first frame of a GIF onto a white canvas as opaque interleaved RGB8.
pub fn decode_gif(bytes: &[u8], max_pixels: u64) -> Result<DecodedRaster> {
    let (screen_width, screen_height) = read_gif_dimensions(bytes)?;
    assert_pixel_limit(screen_width, screen_height, max_pixels)?;

    // SAFETY(bounds): pixel limit is enforced above; indexed output, frame consistency,
    // and an explicit byte-capped `MemoryLimit` are configured immediately below.
    #[allow(clippy::disallowed_methods)]
    let mut options = gif::DecodeOptions::new();
    // Decode indexed indices (1 Bpp) instead of RGBA (4 Bpp + 1 Bpp converter
    // scratch) so peak decode memory stays at 4 Bpp (1 Bpp frame + 3 Bpp RGB).
    options.set_color_output(gif::ColorOutput::Indexed);
    options.check_frame_consistency(true);
    let max_bytes = (screen_width as usize)
        .checked_mul(screen_height as usize)
        .and_then(|b| b.checked_add(GIF_DECODER_OVERHEAD_BYTES))
        .ok_or("GIF buffer size overflow")?;
    let limit = NonZeroU64::new(max_bytes as u64).ok_or("GIF memory limit must be positive")?;
    options.set_memory_limit(gif::MemoryLimit::Bytes(limit));

    let mut decoder = options
        .read_info(Cursor::new(bytes))
        .map_err(|error| format!("Invalid GIF image: {error}"))?;
    let global_palette = decoder.global_palette().map(<[u8]>::to_vec);
    let frame = decoder
        .read_next_frame()
        .map_err(|error| format!("GIF frame is not decodable: {error}"))?
        .ok_or("GIF contains no decodable frames")?;
    let palette = frame
        .palette
        .as_deref()
        .or(global_palette.as_deref())
        .ok_or("GIF frame has no color palette")?;

    let canvas_w = screen_width as usize;
    let canvas_h = screen_height as usize;
    let out_len = canvas_w
        .checked_mul(canvas_h)
        .and_then(|p| p.checked_mul(3))
        .ok_or("GIF output buffer size overflow")?;
    let mut rgb = vec![255u8; out_len];

    composite_frame(&mut rgb, canvas_w, canvas_h, frame, palette);

    Ok(DecodedRaster {
        width: screen_width,
        height: screen_height,
        rgb,
        dpi: None,
        icc_profile: None,
    })
}

/// Paints the frame's palette colors onto the white canvas where it overlaps;
/// transparent and out-of-palette indices stay white.
fn composite_frame(
    rgb: &mut [u8],
    canvas_w: usize,
    canvas_h: usize,
    frame: &gif::Frame<'_>,
    palette: &[u8],
) {
    let mut colors = [[255u8; 3]; 256];
    for (slot, color) in colors.iter_mut().zip(palette.chunks_exact(3)) {
        slot.copy_from_slice(color);
    }
    if let Some(transparent) = frame.transparent {
        colors[usize::from(transparent)] = [255; 3];
    }
    let (left, top) = (usize::from(frame.left), usize::from(frame.top));
    let frame_w = usize::from(frame.width);
    let copy_w = frame_w.min(canvas_w.saturating_sub(left));
    let copy_h = usize::from(frame.height).min(canvas_h.saturating_sub(top));
    let src = frame.buffer.as_ref();
    for y in 0..copy_h {
        let src_start = y * frame_w;
        let row_len = src.len().saturating_sub(src_start).min(copy_w);
        if row_len == 0 {
            break;
        }
        let dst_start = ((top + y) * canvas_w + left) * 3;
        for (&index, pixel) in src[src_start..src_start + row_len]
            .iter()
            .zip(rgb[dst_start..dst_start + row_len * 3].chunks_exact_mut(3))
        {
            pixel.copy_from_slice(&colors[usize::from(index)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_transparent_gif_composited_over_white() {
        let mut bytes = Vec::new();
        {
            let palette = [255, 0, 0, 0, 0, 255];
            let mut encoder = gif::Encoder::new(&mut bytes, 2, 1, &palette).unwrap();
            let mut frame = gif::Frame::from_indexed_pixels(2, 1, vec![0, 1], Some(1));
            frame.palette = None;
            encoder.write_frame(&frame).unwrap();
        }
        assert_eq!(read_gif_dimensions(&bytes).unwrap(), (2, 1));
        let decoded = decode_gif(&bytes, 100).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
        // Pixel 0 = red, Pixel 1 = transparent -> composited onto white
        assert_eq!(decoded.rgb, vec![255, 0, 0, 255, 255, 255]);
    }

    #[test]
    fn decodes_local_palette_subframe_and_interlaced_gif_onto_white_canvas() {
        let mut bytes = Vec::new();
        {
            let global_palette = [0, 0, 0, 255, 255, 255];
            let mut encoder = gif::Encoder::new(&mut bytes, 3, 2, &global_palette).unwrap();
            let mut frame = gif::Frame::from_indexed_pixels(2, 1, vec![0, 1], Some(1));
            frame.left = 1;
            frame.top = 1;
            frame.interlaced = true;
            frame.palette = Some(vec![10, 20, 30, 40, 50, 60]);
            encoder.write_frame(&frame).unwrap();
        }
        let decoded = decode_gif(&bytes, 100).unwrap();
        assert_eq!((decoded.width, decoded.height), (3, 2));
        // Row 0: untouched white; Row 1: col 0 white, col 1 local palette[0], col 2 transparent -> white.
        assert_eq!(
            decoded.rgb,
            vec![
                255, 255, 255, 255, 255, 255, 255, 255, 255, // row 0
                255, 255, 255, 10, 20, 30, 255, 255, 255, // row 1
            ]
        );
    }

    #[test]
    fn decodes_gif_with_large_comment_extension_before_first_frame() {
        let mut bytes = Vec::new();
        {
            let palette = [10, 20, 30];
            let mut encoder = gif::Encoder::new(&mut bytes, 1, 1, &palette).unwrap();
            let comment = vec![b'A'; 300 * 1024];
            encoder
                .write_raw_extension(
                    gif::AnyExtension(gif::Extension::Comment as u8),
                    &[&comment],
                )
                .unwrap();
            let frame = gif::Frame::from_indexed_pixels(1, 1, vec![0], None);
            encoder.write_frame(&frame).unwrap();
        }
        let decoded = decode_gif(&bytes, 100).unwrap();
        assert_eq!((decoded.width, decoded.height), (1, 1));
        assert_eq!(decoded.rgb, vec![10, 20, 30]);
    }

    #[test]
    fn rejects_gif_over_pixel_limit() {
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, 4, 4, &[0, 0, 0]).unwrap();
            let frame = gif::Frame::from_indexed_pixels(4, 4, vec![0; 16], None);
            encoder.write_frame(&frame).unwrap();
        }
        assert!(decode_gif(&bytes, 15).is_err());
    }

    /// The per-pixel compositing before the palette table, as the oracle.
    fn legacy_composite_frame(
        rgb: &mut [u8],
        canvas_w: usize,
        canvas_h: usize,
        frame: &gif::Frame<'_>,
        palette: &[u8],
    ) {
        let src = frame.buffer.as_ref();
        for fy in 0..usize::from(frame.height) {
            let dst_y = usize::from(frame.top) + fy;
            if dst_y >= canvas_h {
                break;
            }
            for fx in 0..usize::from(frame.width) {
                let dst_x = usize::from(frame.left) + fx;
                if dst_x >= canvas_w {
                    break;
                }
                let Some(&index) = src.get(fy * usize::from(frame.width) + fx) else {
                    break;
                };
                if frame.transparent == Some(index) {
                    continue;
                }
                let offset = usize::from(index) * 3;
                let Some(colors) = palette.get(offset..offset + 3) else {
                    continue;
                };
                let d_off = (dst_y * canvas_w + dst_x) * 3;
                rgb[d_off..d_off + 3].copy_from_slice(colors);
            }
        }
    }

    #[test]
    fn palette_table_composites_like_the_per_pixel_loop() {
        use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(
            std::io::Cursor::new(include_bytes!(
                "../tests/fixtures/prym-p00063-color-scan.jpg"
            )),
            DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB),
        );
        let scan = decoder.decode().unwrap();
        let (width, height) = decoder.dimensions().unwrap();
        // The scan quantized to a 3-3-2 palette.
        let indices: Vec<u8> = scan
            .chunks_exact(3)
            .map(|pixel| (pixel[0] & 0xe0) | ((pixel[1] >> 3) & 0x1c) | (pixel[2] >> 6))
            .collect();
        let full_palette: Vec<u8> = (0..=255u8)
            .flat_map(|index| [index & 0xe0, (index << 3) & 0xe0, (index << 6) & 0xc0])
            .collect();
        let cases = [
            // canvas, frame origin, frame size, palette entries, transparent, kept indices
            (
                (width, height),
                (0, 0),
                (width, height),
                256,
                None,
                usize::MAX,
            ),
            (
                (width, height),
                (0, 0),
                (width, height),
                256,
                Some(0xff),
                usize::MAX,
            ),
            // Offset past the right and bottom edges of the canvas.
            (
                (width, height),
                (37, 51),
                (width, height),
                256,
                Some(0),
                usize::MAX,
            ),
            // A short palette leaves higher indices white.
            (
                (width + 9, height + 4),
                (5, 3),
                (width, height),
                40,
                Some(7),
                usize::MAX,
            ),
            // A frame buffer shorter than the frame ends mid-row.
            (
                (width, height),
                (2, 1),
                (width, height),
                256,
                None,
                width * 100 + 17,
            ),
            // A frame entirely outside the canvas.
            ((64, 64), (70, 0), (width, height), 256, None, usize::MAX),
        ];
        for (index, (canvas, origin, size, entries, transparent, kept)) in
            cases.into_iter().enumerate()
        {
            let frame = gif::Frame {
                left: origin.0 as u16,
                top: origin.1 as u16,
                width: size.0 as u16,
                height: size.1 as u16,
                transparent,
                buffer: std::borrow::Cow::Borrowed(&indices[..kept.min(indices.len())]),
                ..gif::Frame::default()
            };
            let palette = &full_palette[..entries * 3];
            let mut expected = vec![255u8; canvas.0 * canvas.1 * 3];
            legacy_composite_frame(&mut expected, canvas.0, canvas.1, &frame, palette);
            let mut actual = vec![255u8; canvas.0 * canvas.1 * 3];
            composite_frame(&mut actual, canvas.0, canvas.1, &frame, palette);
            assert!(actual == expected, "case {index}");
        }
    }
}
