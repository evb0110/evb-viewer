use std::{
    io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom},
    num::NonZeroUsize,
};

#[cfg(test)]
use std::fs::File;

use tiff::{
    decoder::{ifd::Value as TiffIfdValue, ChunkType, Decoder, DecodingResult, Limits},
    tags::{Tag, Type},
    ColorType as TiffColorType,
};

use evb_image_codecs::{
    ccitt::{decode_g3_rows, decode_g4_rows_slice, decode_modified_huffman_rows},
    composite_channel_over_white, composite_rgba_in_place_over_white, CM_PER_INCH,
};

use crate::{
    bilevel_image_page,
    flate::{deflate_up_filtered_rgb_grayscale, deflate_up_filtered_slices},
    image::{assert_pixel_limit, icc_profile_matches_channels},
    netpbm::{is_rgb_data_grayscale, PbmP4Image},
    pdf::{ImagePage, ImagePayload},
    Result, DEFAULT_DPI,
};

/// T4Options, which says whether Group 3 rows may be two-dimensional.
const T4_OPTIONS_TAG: u16 = 292;
const MAX_TIFF_ICC_PROFILE_BYTES: u64 = 16 * 1024 * 1024;

/// Default frame ceiling for multipage TIFFs, matching the path-backed PDF page ceiling.
pub const DEFAULT_MAX_TIFF_FRAMES: usize = 200_000;

/// Walks the TIFF/BigTIFF IFD offset chain before decoding to reject cyclic IFDs
/// immediately and enforce `max_tiff_frames` without decoding a single frame. Returns the frames
/// in the chain, 0 when the header is not a TIFF's.
pub(crate) fn verify_tiff_ifd_chain<R: Read + Seek>(
    reader: &mut R,
    source_label: &str,
    max_tiff_frames: usize,
) -> Result<usize> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let mut header = [0u8; 8];
    if reader.read_exact(&mut header).is_err() {
        reader.seek(SeekFrom::Start(0))?;
        return Ok(0);
    }
    let little_endian = match &header[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => {
            reader.seek(SeekFrom::Start(0))?;
            return Ok(0);
        }
    };
    let read_u16 = |b: [u8; 2]| {
        if little_endian {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let read_u32 = |b: [u8; 4]| {
        if little_endian {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    };
    let read_u64 = |b: [u8; 8]| {
        if little_endian {
            u64::from_le_bytes(b)
        } else {
            u64::from_be_bytes(b)
        }
    };
    let version = read_u16([header[2], header[3]]);
    let (big_tiff, mut next_ifd) = match version {
        42 => (
            false,
            u64::from(read_u32([header[4], header[5], header[6], header[7]])),
        ),
        43 => {
            let mut ext = [0u8; 8];
            if reader.read_exact(&mut ext).is_err() {
                reader.seek(SeekFrom::Start(0))?;
                return Ok(0);
            }
            (true, read_u64(ext))
        }
        _ => {
            reader.seek(SeekFrom::Start(0))?;
            return Ok(0);
        }
    };

    let mut seen = std::collections::HashSet::new();
    let mut frames = 0usize;
    while next_ifd != 0 {
        frames += 1;
        if !seen.insert(next_ifd) {
            return Err(format!(
                "{source_label}, frame {frames}: TIFF contains a cyclic IFD chain"
            )
            .into());
        }
        if frames > max_tiff_frames {
            return Err(format!(
                "{source_label}, frame {frames}: TIFF frame count is capped at {max_tiff_frames}"
            )
            .into());
        }
        if next_ifd >= file_len || reader.seek(SeekFrom::Start(next_ifd)).is_err() {
            break;
        }
        if big_tiff {
            let mut count_buf = [0u8; 8];
            if reader.read_exact(&mut count_buf).is_err() {
                break;
            }
            let entry_count = read_u64(count_buf);
            let Some(entries_bytes) = entry_count.checked_mul(20) else {
                break;
            };
            let Some(next_pos) = next_ifd
                .checked_add(8)
                .and_then(|pos| pos.checked_add(entries_bytes))
            else {
                break;
            };
            if next_pos.saturating_add(8) > file_len
                || reader.seek(SeekFrom::Start(next_pos)).is_err()
            {
                break;
            }
            let mut off_buf = [0u8; 8];
            if reader.read_exact(&mut off_buf).is_err() {
                break;
            }
            next_ifd = read_u64(off_buf);
        } else {
            let mut count_buf = [0u8; 2];
            if reader.read_exact(&mut count_buf).is_err() {
                break;
            }
            let entry_count = u64::from(read_u16(count_buf));
            let next_pos = next_ifd + 2 + entry_count * 12;
            if next_pos.saturating_add(4) > file_len
                || reader.seek(SeekFrom::Start(next_pos)).is_err()
            {
                break;
            }
            let mut off_buf = [0u8; 4];
            if reader.read_exact(&mut off_buf).is_err() {
                break;
            }
            next_ifd = u64::from(read_u32(off_buf));
        }
    }
    reader.seek(SeekFrom::Start(0))?;
    Ok(frames)
}

pub(crate) fn read_tiff_pdf_pages_from_bytes(
    bytes: &[u8],
    max_pixels: u64,
    default_dpi: Option<u32>,
    max_tiff_frames: usize,
) -> Result<Vec<ImagePage>> {
    let mut pages = Vec::new();
    visit_tiff_pdf_pages_from_bytes(bytes, max_pixels, default_dpi, max_tiff_frames, |page| {
        pages.push(page);
        Ok(())
    })?;
    Ok(pages)
}

pub(crate) fn visit_tiff_pdf_pages_from_bytes(
    bytes: &[u8],
    max_pixels: u64,
    default_dpi: Option<u32>,
    max_tiff_frames: usize,
    on_page: impl FnMut(ImagePage) -> Result<()>,
) -> Result<usize> {
    visit_tiff_pdf_pages_from_bytes_budgeted(
        bytes,
        max_pixels,
        default_dpi,
        max_tiff_frames,
        None,
        on_page,
    )
}

#[cfg(not(target_family = "wasm"))]
pub(crate) enum TiffBudget<'a, 'b> {
    Standalone(&'a crate::PipelineBudget, usize),
    /// Page-scoped reservation used by `FramePolicy::ExactlyOne`, which retains
    /// frame 0's encoded payload across subsequent frame counting.
    Page(&'b mut crate::PageBytesReservation<'a>),
    /// Page-scoped reservation used by streamed `InputSource::Bytes`
    /// (`FramePolicy::All`), which keeps source bytes reserved across frames
    /// and shrinks back to that base after every frame is written.
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    StreamedPage(&'b mut crate::PageBytesReservation<'a>),
}

#[cfg(target_family = "wasm")]
pub(crate) enum TiffBudget<'a, 'b> {
    #[allow(dead_code)]
    _Wasm(std::marker::PhantomData<(&'a (), &'b ())>),
}

pub(crate) fn visit_tiff_pdf_pages_from_bytes_budgeted(
    bytes: &[u8],
    max_pixels: u64,
    default_dpi: Option<u32>,
    max_tiff_frames: usize,
    budget: Option<TiffBudget<'_, '_>>,
    on_page: impl FnMut(ImagePage) -> Result<()>,
) -> Result<usize> {
    visit_tiff_pdf_pages_from_reader(
        Cursor::new(bytes),
        "in-memory TIFF",
        max_pixels,
        default_dpi,
        max_tiff_frames,
        budget,
        on_page,
    )
}

#[cfg(test)]
pub(crate) fn visit_tiff_pdf_pages(
    path: &std::path::Path,
    max_pixels: u64,
    default_dpi: Option<u32>,
    max_tiff_frames: usize,
    on_page: impl FnMut(ImagePage) -> Result<()>,
) -> Result<usize> {
    visit_tiff_pdf_pages_from_reader(
        File::open(path)?,
        &path.to_string_lossy(),
        max_pixels,
        default_dpi,
        max_tiff_frames,
        None,
        on_page,
    )
}

/// `flate2::zio::Writer::new` (`flate2 1.1.10`) allocates a dedicated 32 KiB
/// staging buffer alongside the output `Vec<u8>`.
#[cfg(not(target_family = "wasm"))]
const FLATE_WRITER_STAGING_BYTES: u64 = 32 * 1024;
/// Pinned `zlib-rs` deflate backend state allocated at `ZlibEncoder`
/// construction (~379,968 bytes across compression levels, rounded up with
/// headroom).
#[cfg(not(target_family = "wasm"))]
const FLATE_BACKEND_STATE_BYTES: u64 = 384 * 1024;
/// Combined fixed heap allocation of a live `flate2::write::ZlibEncoder`
/// (`32 KiB` staging buffer + `384 KiB` `zlib-rs` backend state = `416 KiB`).
#[cfg(not(target_family = "wasm"))]
const FLATE_ENCODER_FIXED_OVERHEAD_BYTES: u64 =
    FLATE_WRITER_STAGING_BYTES + FLATE_BACKEND_STATE_BYTES;

/// Peak heap `deflate_up_filtered_slices` holds beyond its source raster
/// while encoding `rows` rows of `bytes_per_row` bytes: the filter-row scratch
/// buffer (`bytes_per_row + 1`), the live `flate2` + `zlib-rs` encoder
/// (`FLATE_ENCODER_FIXED_OVERHEAD_BYTES`), and the output `Vec<u8>`, which
/// grows by doubling up to twice the worst-case stream before `finish()` and
/// `shrink_to_fit()`.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn estimate_up_filtered_flate_working_set_bytes(bytes_per_row: u64, rows: u64) -> u64 {
    // Each row carries one predictor byte.
    let flate_input_bytes = bytes_per_row.saturating_mul(rows).saturating_add(rows);
    let encoded_upper =
        flate_input_bytes.saturating_add(flate_worst_case_overhead(flate_input_bytes));
    bytes_per_row
        .saturating_add(1)
        .saturating_add(FLATE_ENCODER_FIXED_OVERHEAD_BYTES)
        .saturating_add(encoded_upper.saturating_mul(2))
}

#[cfg(not(target_family = "wasm"))]
fn flate_worst_case_overhead(raw_bytes: u64) -> u64 {
    // RFC 1950 zlib header/trailer (6 bytes) + RFC 1951 stored-block framing
    // (5 bytes per 65,535-byte block; conservatively per 16 KiB) + margin.
    raw_bytes
        .div_ceil(16_384)
        .saturating_mul(5)
        .saturating_add(64)
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn probe_tiff_weight(bytes: &[u8], budget: u64) -> Option<u64> {
    let mut decoder = Decoder::new(BufReader::new(Cursor::new(bytes))).ok()?;
    let mut weight = bytes.len() as u64;
    // Workers keep the entire book until its turn in the ordered writer.
    for _ in 0..DEFAULT_MAX_TIFF_FRAMES {
        let (w, h) = decoder.dimensions().ok()?;
        let orientation = read_tiff_orientation(&mut decoder);
        let color = resolve_tiff_pdf_color_type(&mut decoder).ok()?;
        weight = weight
            .checked_add(estimate_tiff_frame_decode_bytes(w, h, color, orientation))?
            .checked_add(estimate_tiff_pdf_encoded_stream_upper_bound(
                w,
                h,
                color,
                orientation,
            ))?
            .checked_add(tiff_profile_len(&mut decoder))?;
        if weight > budget {
            return None;
        }
        if !decoder.more_images() {
            return Some(weight);
        }
        decoder.next_image().ok()?;
    }
    None
}

#[cfg(not(target_family = "wasm"))]
fn estimate_tiff_frame_decode_bytes(
    width: u32,
    height: u32,
    color_type: TiffColorType,
    orientation: u16,
) -> u64 {
    if color_type == TiffColorType::Gray(1) {
        let src_bytes = u64::from(width)
            .div_ceil(8)
            .saturating_mul(u64::from(height));
        return if orientation != 1 {
            let (oriented_width, oriented_height) = if swaps_tiff_axes(orientation) {
                (height, width)
            } else {
                (width, height)
            };
            let dst_bytes = u64::from(oriented_width)
                .div_ceil(8)
                .saturating_mul(u64::from(oriented_height));
            src_bytes.saturating_add(dst_bytes)
        } else {
            src_bytes
        };
    }

    let base_bytes = match color_type {
        TiffColorType::Gray(8) => u64::from(width).saturating_mul(u64::from(height)),
        TiffColorType::GrayA(8) => u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(2),
        TiffColorType::RGB(8) => u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(3),
        TiffColorType::RGBA(8) => u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(4),
        _ => u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(4),
    };
    if orientation != 1 {
        base_bytes.saturating_mul(2)
    } else {
        base_bytes
    }
}

/// Independent upper bound on the retained PDF stream bytes emitted for one
/// TIFF frame (including 1 predictor byte per row plus worst-case Flate framing
/// for 8-bit rasters, and worst-case Flate framing for bilevel streams).
#[cfg(not(target_family = "wasm"))]
pub(crate) fn estimate_tiff_pdf_encoded_stream_upper_bound(
    width: u32,
    height: u32,
    color_type: TiffColorType,
    orientation: u16,
) -> u64 {
    let (oriented_width, oriented_height) = if swaps_tiff_axes(orientation) {
        (height, width)
    } else {
        (width, height)
    };
    match color_type {
        TiffColorType::Gray(1) => {
            let bitmap_bytes = u64::from(oriented_width)
                .div_ceil(8)
                .saturating_mul(u64::from(oriented_height));
            // `BilevelStream::encode` keeps the smallest of Flate, CCITT G4,
            // and JBIG2, so the retained stream is bounded by worst-case Flate.
            bitmap_bytes.saturating_add(flate_worst_case_overhead(bitmap_bytes))
        }
        TiffColorType::Gray(8)
        | TiffColorType::GrayA(8)
        | TiffColorType::RGB(8)
        | TiffColorType::RGBA(8) => {
            let colors = match color_type {
                TiffColorType::Gray(8) | TiffColorType::GrayA(8) => 1u64,
                _ => 3u64,
            };
            let raw_bytes = u64::from(oriented_width)
                .saturating_mul(u64::from(oriented_height))
                .saturating_mul(colors);
            // `deflate_up_filtered_slices` prefixes each row with 1 predictor byte.
            let flate_input_bytes = raw_bytes.saturating_add(u64::from(oriented_height));
            flate_input_bytes.saturating_add(flate_worst_case_overhead(flate_input_bytes))
        }
        _ => estimate_tiff_frame_decode_bytes(width, height, color_type, orientation),
    }
}

/// Estimates the peak working memory while decoding, orienting, and encoding a
/// TIFF frame into its PDF image stream (where the decoded raster, filter-row
/// scratch buffer, and worst-case encoded Flate/CCITT/JBIG2 stream coexist
/// before the raster drops).
#[cfg(not(target_family = "wasm"))]
pub(crate) fn estimate_tiff_pdf_frame_peak_bytes(
    width: u32,
    height: u32,
    color_type: TiffColorType,
    orientation: u16,
) -> u64 {
    estimate_tiff_pdf_frame_peak_bytes_for_layout(width, height, color_type, orientation, false)
}

#[cfg(not(target_family = "wasm"))]
fn estimate_tiff_pdf_frame_peak_bytes_for_layout(
    width: u32,
    height: u32,
    color_type: TiffColorType,
    orientation: u16,
    is_planar: bool,
) -> u64 {
    let decode_bytes = if is_planar && orientation == 1 {
        // Planar RGB/RGBA hold the planar buffer alongside the interleaved 3 Bpp
        // buffer during compositing/interleaving; doubling base_bytes bounds it.
        estimate_tiff_frame_decode_bytes(width, height, color_type, 2)
    } else {
        estimate_tiff_frame_decode_bytes(width, height, color_type, orientation)
    };
    let encoded_upper =
        estimate_tiff_pdf_encoded_stream_upper_bound(width, height, color_type, orientation);
    let (oriented_width, oriented_height) = if swaps_tiff_axes(orientation) {
        (height, width)
    } else {
        (width, height)
    };
    match color_type {
        TiffColorType::Gray(1) => {
            let src_bitmap_bytes = u64::from(width)
                .div_ceil(8)
                .saturating_mul(u64::from(height));
            let dst_bitmap_bytes = u64::from(oriented_width)
                .div_ceil(8)
                .saturating_mul(u64::from(oriented_height));
            let orientation_phase_peak = if orientation != 1 {
                src_bitmap_bytes.saturating_add(dst_bitmap_bytes)
            } else {
                src_bitmap_bytes
            };

            // During `encode_mask_payload` (`pdf.rs`), the three candidate
            // encoders run sequentially while earlier candidates' outputs stay
            // live alongside `mask.bitmap` (`dst_bitmap_bytes`):
            // 1. JBIG2: `mask.bitmap` + encoded candidate + verification bitmap.
            // 2. Flate: `mask.bitmap` + retained JBIG2 +
            //    `FLATE_ENCODER_FIXED_OVERHEAD_BYTES` (32 KiB `flate2`
            //    staging buffer + 384 KiB `zlib-rs` backend state) +
            //    growing Flate output `Vec<u8>`.
            // 3. CCITT Group 4 (when `oriented_width <= u16::MAX`):
            //    `mask.bitmap` + retained JBIG2 + retained shrunk Flate +
            //    `fax::Encoder`'s two `Vec<u32>` transition buffers +
            //    `VecWriter` output `Vec<u8>` (including doubling capacity).
            let jbig2_retained_upper = dst_bitmap_bytes.saturating_mul(2).saturating_add(256);
            let jbig2_subphase_peak = dst_bitmap_bytes
                .saturating_mul(2)
                .saturating_add(jbig2_retained_upper);

            let flate_subphase_peak = dst_bitmap_bytes
                .saturating_add(jbig2_retained_upper)
                .saturating_add(FLATE_ENCODER_FIXED_OVERHEAD_BYTES)
                .saturating_add(encoded_upper.saturating_mul(2));

            let ccitt_subphase_peak = if oriented_width <= u32::from(u16::MAX) {
                let transition_vec_bytes = u64::from(oriented_width)
                    .max(1)
                    .next_power_of_two()
                    .max(4)
                    .saturating_mul(4)
                    .saturating_mul(2);
                let ccitt_initial_bytes = (dst_bitmap_bytes / 4).max(4_096).div_ceil(8);
                let ccitt_worst_len = dst_bitmap_bytes
                    .saturating_mul(7)
                    .saturating_add(u64::from(oriented_height).saturating_mul(2))
                    .saturating_add(4);
                let ccitt_output_cap = ccitt_worst_len.saturating_mul(2).max(ccitt_initial_bytes);
                dst_bitmap_bytes
                    .saturating_add(jbig2_retained_upper)
                    .saturating_add(encoded_upper)
                    .saturating_add(transition_vec_bytes)
                    .saturating_add(ccitt_output_cap)
            } else {
                0
            };

            let encoding_phase_peak = jbig2_subphase_peak
                .max(flate_subphase_peak)
                .max(ccitt_subphase_peak);

            orientation_phase_peak.max(encoding_phase_peak)
        }
        TiffColorType::Gray(8)
        | TiffColorType::GrayA(8)
        | TiffColorType::RGB(8)
        | TiffColorType::RGBA(8) => {
            let (source_colors, output_colors) = match color_type {
                TiffColorType::Gray(8) => (1u64, 1u64),
                TiffColorType::GrayA(8) => (2u64, 1u64),
                TiffColorType::RGB(8) => (3u64, 3u64),
                _ => (4u64, 3u64),
            };
            let oriented_pixels =
                u64::from(oriented_width).saturating_mul(u64::from(oriented_height));
            // For identity orientation, RGBA/GrayA composite in place and retain
            // their decoded source capacity until the raster drops after Flate.
            let retained_raster_bytes = if orientation == 1 {
                oriented_pixels.saturating_mul(source_colors)
            } else {
                oriented_pixels.saturating_mul(output_colors)
            };
            let bytes_per_row = u64::from(oriented_width).saturating_mul(output_colors);
            let encode_peak =
                retained_raster_bytes.saturating_add(estimate_up_filtered_flate_working_set_bytes(
                    bytes_per_row,
                    u64::from(oriented_height),
                ));
            decode_bytes.max(encode_peak)
        }
        _ => decode_bytes,
    }
}

/// Estimates peak working memory while encoding a bilevel bitmap (`PbmP4Image`)
/// through `BilevelStream::encode` (JBIG2, Flate, and CCITT Group 4 candidates).
#[cfg(not(target_family = "wasm"))]
pub(crate) fn estimate_bilevel_encode_peak_bytes(width: u32, height: u32) -> u64 {
    estimate_tiff_pdf_frame_peak_bytes(width, height, TiffColorType::Gray(1), 1)
}

fn frame_pixel_limit(color_type: TiffColorType, max_pixels: u64) -> u64 {
    if color_type == TiffColorType::Gray(1) && !cfg!(target_family = "wasm") {
        max_pixels
            .saturating_mul(8)
            .min(crate::DEFAULT_MAX_BILEVEL_PIXELS)
    } else {
        max_pixels
    }
}

/// Fast metadata-only IFD probe for byte-backed TIFFs so ordered admission can
/// reserve peak decode+encode memory and release the admission turn before
/// running raster decoding and Flate encoding in parallel.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn probe_tiff_pdf_peak_bytes_from_bytes(
    bytes: &[u8],
    max_pixels: u64,
    max_tiff_frames: usize,
) -> u64 {
    if verify_tiff_ifd_chain(&mut Cursor::new(bytes), "in-memory TIFF", max_tiff_frames).is_err() {
        return 0;
    }
    let Ok(mut decoder) = Decoder::new(BufReader::new(Cursor::new(bytes))) else {
        return 0;
    };
    let mut peak = 0u64;
    let mut first_retained_upper = 0u64;
    let mut frame_count = 0usize;
    loop {
        if frame_count >= max_tiff_frames {
            break;
        }
        let Ok((width, height)) = decoder.dimensions() else {
            break;
        };
        let orientation = read_tiff_orientation(&mut decoder);
        let Ok(color_type) = resolve_tiff_pdf_color_type(&mut decoder) else {
            break;
        };
        if assert_pixel_limit(width, height, frame_pixel_limit(color_type, max_pixels)).is_err() {
            break;
        }
        let is_planar = is_tiff_planar(&mut decoder);
        let profile_len = tiff_profile_len(&mut decoder);
        let frame_peak = estimate_tiff_pdf_frame_peak_bytes_for_layout(
            width,
            height,
            color_type,
            orientation,
            is_planar,
        )
        .saturating_add(profile_len);
        if frame_count == 0 {
            peak = frame_peak;
            first_retained_upper = estimate_tiff_pdf_encoded_stream_upper_bound(
                width,
                height,
                color_type,
                orientation,
            )
            .saturating_add(profile_len);
        } else {
            // While counting subsequent frames in ExactlyOne mode, frame 0's
            // compressed ImagePage remains retained alongside the next frame.
            peak = peak.max(first_retained_upper.saturating_add(frame_peak));
        }
        frame_count += 1;
        if !decoder.more_images() || decoder.next_image().is_err() {
            break;
        }
    }
    peak
}

/// The frames that `visit_tiff_pdf_pages_from_reader` steps through, without their pixels.
pub(crate) fn count_tiff_pages<R: Read + Seek>(reader: R) -> Result<usize> {
    let mut decoder = Decoder::new(BufReader::new(reader))?;
    let mut pages = 1;
    while decoder.more_images() {
        decoder.next_image()?;
        pages += 1;
    }
    Ok(pages)
}

pub(crate) fn visit_tiff_pdf_pages_from_reader<R: Read + Seek>(
    mut reader: R,
    source_label: &str,
    max_pixels: u64,
    default_dpi: Option<u32>,
    max_tiff_frames: usize,
    #[cfg_attr(target_family = "wasm", allow(unused_variables, unused_mut))] mut budget: Option<
        TiffBudget<'_, '_>,
    >,
    mut on_page: impl FnMut(ImagePage) -> Result<()>,
) -> Result<usize> {
    verify_tiff_ifd_chain(&mut reader, source_label, max_tiff_frames)?;
    let frame_error = |frame: usize, error: Box<dyn std::error::Error>| {
        let detail = evb_native_support::NativeErrorEnvelope::from_error(error.as_ref());
        crate::NativeError::new(
            detail.code,
            format!("{source_label}, frame {frame}: {}", detail.message),
        )
    };
    let mut decoder = Decoder::new(BufReader::with_capacity(256 * 1024, reader))
        .map_err(|err| frame_error(1, err.into()))?;
    let mut page_count = 0;

    loop {
        let frame = page_count + 1;
        let failed = |err| frame_error(frame, err);
        if frame > max_tiff_frames {
            return Err(
                failed(format!("TIFF frame count is capped at {max_tiff_frames}").into()).into(),
            );
        }

        let (width, height) = decoder.dimensions().map_err(|err| failed(err.into()))?;
        let orientation = read_tiff_orientation(&mut decoder);
        let dpi = f64::from(default_dpi.unwrap_or(DEFAULT_DPI));
        let (dpi_x, dpi_y) =
            read_tiff_dpi_axes(&mut decoder, orientation, dpi).unwrap_or((dpi, dpi));
        let color_type = resolve_tiff_pdf_color_type(&mut decoder).map_err(failed)?;
        assert_pixel_limit(width, height, frame_pixel_limit(color_type, max_pixels))
            .map_err(failed)?;
        let is_planar = is_tiff_planar(&mut decoder);
        let associated_alpha =
            matches!(color_type, TiffColorType::GrayA(8) | TiffColorType::RGBA(8))
                && read_tiff_associated_alpha(&mut decoder).map_err(failed)?;
        let profile_len = tiff_profile_len(&mut decoder);
        #[cfg(not(target_family = "wasm"))]
        let (mut standalone_reservation, page_base_bytes) = {
            let estimated = estimate_tiff_pdf_frame_peak_bytes_for_layout(
                width,
                height,
                color_type,
                orientation,
                is_planar,
            )
            .saturating_add(profile_len);
            match budget.as_mut() {
                Some(TiffBudget::Standalone(pipeline_budget, seq)) => (
                    Some(pipeline_budget.reserve_standalone_bytes(*seq, estimated)?),
                    None,
                ),
                Some(TiffBudget::Page(reservation) | TiffBudget::StreamedPage(reservation)) => {
                    let base = reservation.held_bytes();
                    reservation.reserve_additional(estimated)?;
                    (None, Some(base))
                }
                None => (None, None),
            }
        };
        let profile = read_tiff_icc_profile(&mut decoder, profile_len, color_type);
        let page = if color_type == TiffColorType::Gray(1) {
            let image = orient_tiff_bilevel(
                read_tiff_bilevel_frame(&mut decoder, width, height).map_err(failed)?,
                orientation,
            )
            .map_err(failed)?;
            let mut page = bilevel_image_page(image, dpi_x, dpi_y).map_err(failed)?;
            page.icc_profile = profile;
            page
        } else {
            // tiff 0.11.3 computes tiled bottom-row padding from the global chunk
            // index instead of the per-plane index (image-rs/image-tiff#403), which
            // panics in `expand_chunk` on planes 1+ when `height % TileLength != 0`.
            if is_planar {
                if let Some(tile_length) = decoder
                    .find_tag_unsigned::<u32>(Tag::TileLength)
                    .map_err(|err| failed(err.into()))?
                {
                    if tile_length == 0 || height % tile_length != 0 {
                        return Err(failed(
                            "Planar tiled TIFF frames with partial bottom tiles are not supported by tiff 0.11.3"
                                .into(),
                        ).into());
                    }
                }
            }
            let source_channels = tiff_pdf_source_channels(color_type).map_err(failed)?;
            decoder =
                configure_tiff_frame_limits(decoder, width, height, source_channels, is_planar)
                    .map_err(failed)?;
            let mut decoded = DecodingResult::U8(Vec::new());
            // SAFETY(bounds): dimensions, pixel limit, sample type, planar tile edge case,
            // PipelineBudget reservation, and `configure_tiff_frame_limits` are all enforced above.
            #[allow(clippy::disallowed_methods)]
            let layout = decoder
                .read_image_to_buffer(&mut decoded)
                .map_err(|err| failed(err.into()))?;
            build_tiff_pdf_page_from_layout(
                width,
                height,
                (dpi_x, dpi_y),
                color_type,
                orientation,
                associated_alpha,
                decoded,
                layout.planes,
                layout.plane_stride.map(NonZeroUsize::get),
                layout.row_stride.map(NonZeroUsize::get),
                layout.complete_len,
                profile,
            )
            .map_err(failed)?
        };
        #[cfg(not(target_family = "wasm"))]
        let page_payload_bytes = page.payload_bytes();
        #[cfg(not(target_family = "wasm"))]
        if let Some(reservation) = standalone_reservation.as_mut() {
            reservation.shrink_to(page_payload_bytes);
        } else if let (
            Some(base),
            Some(TiffBudget::Page(reservation) | TiffBudget::StreamedPage(reservation)),
        ) = (page_base_bytes, budget.as_mut())
        {
            reservation.shrink_to(base.saturating_add(page_payload_bytes));
        }
        on_page(page)?;
        #[cfg(not(target_family = "wasm"))]
        drop(standalone_reservation);
        #[cfg(not(target_family = "wasm"))]
        match (page_base_bytes, budget.as_mut()) {
            (Some(base), Some(TiffBudget::Page(reservation))) => {
                // Keep only the first frame's payload accounted if caller retained
                // it; subsequent frames are immediately discarded after counting.
                if page_count > 0 {
                    reservation.shrink_to(base);
                }
            }
            (Some(base), Some(TiffBudget::StreamedPage(reservation))) => {
                // Every streamed frame is written and dropped inside `on_page`,
                // so shrink back to the base source-bytes reservation between frames.
                reservation.shrink_to(base);
            }
            _ => {}
        }
        page_count += 1;

        if !decoder.more_images() {
            break;
        }
        decoder
            .next_image()
            .map_err(|err| frame_error(page_count + 1, err.into()))?;
    }

    Ok(page_count)
}

/// Resolves and validates the frame's TIFF color type before its raster is
/// decoded: 1-bit bilevel frames and unsigned 8-bit gray, gray-alpha, RGB, or
/// RGBA samples are supported.
fn resolve_tiff_pdf_color_type<R: Read + Seek>(decoder: &mut Decoder<R>) -> Result<TiffColorType> {
    let color_type = decoder.colortype()?;
    match color_type {
        TiffColorType::Gray(1) => Ok(TiffColorType::Gray(1)),
        TiffColorType::Gray(8)
        | TiffColorType::GrayA(8)
        | TiffColorType::RGB(8)
        | TiffColorType::RGBA(8) => {
            ensure_unsigned_tiff_samples(decoder, "native PDF fast path")?;
            Ok(color_type)
        }
        // `tiff 0.11` reports 2-sample grayscale+alpha (BlackIsZero with omitted
        // ExtraSamples or ExtraSamples 1/2) as `Multiband { bit_depth: 8, num_samples: 2 }`.
        TiffColorType::Multiband {
            bit_depth: 8,
            num_samples: 2,
        } => {
            let is_black_is_zero =
                decoder.find_tag_unsigned::<u16>(Tag::PhotometricInterpretation)? == Some(1);
            let extra_samples = decoder
                .find_tag_unsigned_vec::<u16>(Tag::ExtraSamples)?
                .unwrap_or_default();
            if is_black_is_zero
                && (extra_samples.is_empty() || matches!(extra_samples.as_slice(), [1] | [2]))
            {
                ensure_unsigned_tiff_samples(decoder, "native PDF fast path")?;
                Ok(TiffColorType::GrayA(8))
            } else {
                Err(unsupported_tiff_sample_type(
                    color_type,
                    "native PDF fast path",
                ))
            }
        }
        _ => Err(unsupported_tiff_sample_type(
            color_type,
            "native PDF fast path",
        )),
    }
}

fn is_tiff_planar<R: Read + Seek>(decoder: &mut Decoder<R>) -> bool {
    decoder
        .find_tag_unsigned::<u16>(Tag::PlanarConfiguration)
        .ok()
        .flatten()
        == Some(2)
}

fn tiff_pdf_source_channels(color_type: TiffColorType) -> Result<usize> {
    match color_type {
        TiffColorType::Gray(8) => Ok(1),
        TiffColorType::GrayA(8) => Ok(2),
        TiffColorType::RGB(8) => Ok(3),
        TiffColorType::RGBA(8) => Ok(4),
        _ => Err(unsupported_tiff_sample_type(
            color_type,
            "native PDF fast path",
        )),
    }
}

/// Sizes `tiff`'s per-frame decoding and strip allowances for an admitted frame
/// so single-strip uncompressed high-DPI exports (such as 600 DPI RGBA pages
/// above `tiff`'s 128 MiB default) decode without widening IFD tag limits.
fn configure_tiff_frame_limits<R: Read + Seek>(
    mut decoder: Decoder<R>,
    width: u32,
    height: u32,
    source_channels: usize,
    is_planar: bool,
) -> Result<Decoder<R>> {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    let decoded_bytes = usize::try_from(pixels.saturating_mul(source_channels as u64))
        .map_err(|_| "TIFF frame dimensions exceed the address space")?;
    let raw_samples = u64::from(
        decoder
            .find_tag_unsigned::<u16>(Tag::SamplesPerPixel)?
            .unwrap_or(source_channels as u16),
    )
    .clamp(source_channels as u64, 16);
    let raw_bytes = usize::try_from(pixels.saturating_mul(raw_samples))
        .map_err(|_| "TIFF frame dimensions exceed the address space")?;
    let mut limits = Limits::default();
    limits.decoding_buffer_size =
        limits
            .decoding_buffer_size
            .max(if is_planar { raw_bytes } else { decoded_bytes });
    // Allow bounded framing overhead on single-strip compressed frames (such as
    // Deflate stored blocks) without widening the decoded raster buffer limit.
    let encoded_strip_allowance = raw_bytes
        .saturating_add(raw_bytes / 64)
        .saturating_add(64 * 1024);
    limits.intermediate_buffer_size = limits.intermediate_buffer_size.max(encoded_strip_allowance);
    Ok(decoder.with_limits(limits))
}

fn read_tiff_associated_alpha<R: Read + Seek>(decoder: &mut Decoder<R>) -> Result<bool> {
    Ok(decoder
        .find_tag_unsigned_vec::<u16>(Tag::ExtraSamples)?
        .is_some_and(|samples| samples.first() == Some(&1)))
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn neon_composite_unassoc_u8x16(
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

fn composite_gray_alpha_onto_white_in_place(
    mut pixels: Vec<u8>,
    associated_alpha: bool,
) -> Vec<u8> {
    let pixel_count = pixels.len() / 2;
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vdup_n_u8, vdupq_n_u16, vld2q_u8, vmvnq_u8, vqaddq_u8, vst1q_u8};
        let ptr = pixels.as_mut_ptr();
        // SAFETY: NEON is baseline on aarch64; `i * 2 + 32 <= pixels.len()`
        // and `i <= i * 2` with all 32 source bytes loaded before storing 16.
        unsafe {
            if associated_alpha {
                while i + 16 <= pixel_count {
                    let px = vld2q_u8(ptr.add(i * 2));
                    let out = vqaddq_u8(px.0, vmvnq_u8(px.1));
                    vst1q_u8(ptr.add(i), out);
                    i += 16;
                }
            } else {
                let c255_8 = vdup_n_u8(255);
                let c127_16 = vdupq_n_u16(127);
                let c1_16 = vdupq_n_u16(1);
                while i + 16 <= pixel_count {
                    let px = vld2q_u8(ptr.add(i * 2));
                    let inv_a = vmvnq_u8(px.1);
                    let out =
                        neon_composite_unassoc_u8x16(px.0, px.1, inv_a, c255_8, c127_16, c1_16);
                    vst1q_u8(ptr.add(i), out);
                    i += 16;
                }
            }
        }
    }
    if associated_alpha {
        while i < pixel_count {
            let src = i * 2;
            pixels[i] = pixels[src].saturating_add(255 - pixels[src + 1]);
            i += 1;
        }
    } else {
        while i < pixel_count {
            let src = i * 2;
            let a = pixels[src + 1];
            pixels[i] = if a == 255 {
                pixels[src]
            } else {
                composite_channel_over_white(pixels[src], a)
            };
            i += 1;
        }
    }
    pixels.truncate(pixel_count);
    pixels
}

fn composite_rgba_onto_white_in_place(mut pixels: Vec<u8>, associated_alpha: bool) -> Vec<u8> {
    let pixel_count = pixels.len() / 4;
    if !associated_alpha {
        composite_rgba_in_place_over_white(&mut pixels, pixel_count);
    } else {
        let mut i = 0usize;
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::aarch64::{uint8x16x3_t, vld4q_u8, vmvnq_u8, vqaddq_u8, vst3q_u8};
            let ptr = pixels.as_mut_ptr();
            // SAFETY: NEON is baseline on aarch64; `i * 4 + 64 <= pixels.len()`
            // and `i * 3 <= i * 4`, with all 64 source bytes loaded before storing 48.
            unsafe {
                while i + 16 <= pixel_count {
                    let px = vld4q_u8(ptr.add(i * 4));
                    let inv_a = vmvnq_u8(px.3);
                    let out = uint8x16x3_t(
                        vqaddq_u8(px.0, inv_a),
                        vqaddq_u8(px.1, inv_a),
                        vqaddq_u8(px.2, inv_a),
                    );
                    vst3q_u8(ptr.add(i * 3), out);
                    i += 16;
                }
            }
        }
        while i < pixel_count {
            let src = i * 4;
            let dst = i * 3;
            let inv_a = 255 - pixels[src + 3];
            pixels[dst] = pixels[src].saturating_add(inv_a);
            pixels[dst + 1] = pixels[src + 1].saturating_add(inv_a);
            pixels[dst + 2] = pixels[src + 2].saturating_add(inv_a);
            i += 1;
        }
    }
    pixels.truncate(pixel_count * 3);
    pixels
}

const DECODED_LEN_ERR: &str = "Decoded TIFF payload length does not match image dimensions";

#[allow(clippy::too_many_arguments)]
fn composite_planar_tiff_pixels(
    mut pixels: Vec<u8>,
    width: usize,
    height: usize,
    color_type: TiffColorType,
    associated_alpha: bool,
    planes: usize,
    plane_stride: usize,
    row_stride: usize,
) -> Result<Vec<u8>> {
    let source_channels = tiff_pdf_source_channels(color_type)?;
    if planes < source_channels || row_stride < width {
        return Err(DECODED_LEN_ERR.into());
    }
    let plane_used = row_stride.checked_mul(height).ok_or(DECODED_LEN_ERR)?;
    let required_len = plane_stride
        .checked_mul(source_channels - 1)
        .and_then(|offset| offset.checked_add(plane_used))
        .ok_or(DECODED_LEN_ERR)?;
    if plane_stride < plane_used || pixels.len() < required_len {
        return Err(DECODED_LEN_ERR.into());
    }
    let pixel_count = width.checked_mul(height).ok_or(DECODED_LEN_ERR)?;
    match color_type {
        TiffColorType::GrayA(8) => {
            for y in 0..height {
                let row_src = y * row_stride;
                let row_dst = y * width;
                let (gray_part, alpha_part) = pixels.split_at_mut(plane_stride);
                let alpha_row = &alpha_part[row_src..row_src + width];
                if associated_alpha {
                    for x in 0..width {
                        gray_part[row_dst + x] =
                            gray_part[row_src + x].saturating_add(255 - alpha_row[x]);
                    }
                } else {
                    for x in 0..width {
                        let a = alpha_row[x];
                        gray_part[row_dst + x] = if a == 255 {
                            gray_part[row_src + x]
                        } else {
                            composite_channel_over_white(gray_part[row_src + x], a)
                        };
                    }
                }
            }
            pixels.truncate(pixel_count);
            Ok(pixels)
        }
        TiffColorType::RGB(8) => {
            let mut rgb = vec![0u8; pixel_count.checked_mul(3).ok_or(DECODED_LEN_ERR)?];
            let p0 = &pixels[..plane_used];
            let p1 = &pixels[plane_stride..plane_stride + plane_used];
            let p2 = &pixels[plane_stride * 2..plane_stride * 2 + plane_used];
            for y in 0..height {
                let rs = y * row_stride;
                let r_row = &p0[rs..rs + width];
                let g_row = &p1[rs..rs + width];
                let b_row = &p2[rs..rs + width];
                let dst_row = &mut rgb[y * width * 3..(y + 1) * width * 3];
                let mut x = 0usize;
                #[cfg(target_arch = "aarch64")]
                {
                    use std::arch::aarch64::{uint8x16x3_t, vld1q_u8, vst3q_u8};
                    // SAFETY: NEON is baseline on aarch64; `x + 16 <= width`.
                    unsafe {
                        while x + 16 <= width {
                            let out = uint8x16x3_t(
                                vld1q_u8(r_row.as_ptr().add(x)),
                                vld1q_u8(g_row.as_ptr().add(x)),
                                vld1q_u8(b_row.as_ptr().add(x)),
                            );
                            vst3q_u8(dst_row.as_mut_ptr().add(x * 3), out);
                            x += 16;
                        }
                    }
                }
                while x < width {
                    let d = x * 3;
                    dst_row[d] = r_row[x];
                    dst_row[d + 1] = g_row[x];
                    dst_row[d + 2] = b_row[x];
                    x += 1;
                }
            }
            Ok(rgb)
        }
        TiffColorType::RGBA(8) => {
            let mut rgb = vec![0u8; pixel_count.checked_mul(3).ok_or(DECODED_LEN_ERR)?];
            let p0 = &pixels[..plane_used];
            let p1 = &pixels[plane_stride..plane_stride + plane_used];
            let p2 = &pixels[plane_stride * 2..plane_stride * 2 + plane_used];
            let p3 = &pixels[plane_stride * 3..plane_stride * 3 + plane_used];
            for y in 0..height {
                let rs = y * row_stride;
                let r_row = &p0[rs..rs + width];
                let g_row = &p1[rs..rs + width];
                let b_row = &p2[rs..rs + width];
                let a_row = &p3[rs..rs + width];
                let dst_row = &mut rgb[y * width * 3..(y + 1) * width * 3];
                let mut x = 0usize;
                #[cfg(target_arch = "aarch64")]
                {
                    use std::arch::aarch64::{
                        uint8x16x3_t, vdup_n_u8, vdupq_n_u16, vld1q_u8, vmvnq_u8, vqaddq_u8,
                        vst3q_u8,
                    };
                    // SAFETY: NEON is baseline on aarch64; `x + 16 <= width`.
                    unsafe {
                        if associated_alpha {
                            while x + 16 <= width {
                                let inv_a = vmvnq_u8(vld1q_u8(a_row.as_ptr().add(x)));
                                let out = uint8x16x3_t(
                                    vqaddq_u8(vld1q_u8(r_row.as_ptr().add(x)), inv_a),
                                    vqaddq_u8(vld1q_u8(g_row.as_ptr().add(x)), inv_a),
                                    vqaddq_u8(vld1q_u8(b_row.as_ptr().add(x)), inv_a),
                                );
                                vst3q_u8(dst_row.as_mut_ptr().add(x * 3), out);
                                x += 16;
                            }
                        } else {
                            let c255_8 = vdup_n_u8(255);
                            let c127_16 = vdupq_n_u16(127);
                            let c1_16 = vdupq_n_u16(1);
                            while x + 16 <= width {
                                let a = vld1q_u8(a_row.as_ptr().add(x));
                                let inv_a = vmvnq_u8(a);
                                let out = uint8x16x3_t(
                                    neon_composite_unassoc_u8x16(
                                        vld1q_u8(r_row.as_ptr().add(x)),
                                        a,
                                        inv_a,
                                        c255_8,
                                        c127_16,
                                        c1_16,
                                    ),
                                    neon_composite_unassoc_u8x16(
                                        vld1q_u8(g_row.as_ptr().add(x)),
                                        a,
                                        inv_a,
                                        c255_8,
                                        c127_16,
                                        c1_16,
                                    ),
                                    neon_composite_unassoc_u8x16(
                                        vld1q_u8(b_row.as_ptr().add(x)),
                                        a,
                                        inv_a,
                                        c255_8,
                                        c127_16,
                                        c1_16,
                                    ),
                                );
                                vst3q_u8(dst_row.as_mut_ptr().add(x * 3), out);
                                x += 16;
                            }
                        }
                    }
                }
                if associated_alpha {
                    while x < width {
                        let d = x * 3;
                        let inv_a = 255 - a_row[x];
                        dst_row[d] = r_row[x].saturating_add(inv_a);
                        dst_row[d + 1] = g_row[x].saturating_add(inv_a);
                        dst_row[d + 2] = b_row[x].saturating_add(inv_a);
                        x += 1;
                    }
                } else {
                    while x < width {
                        let d = x * 3;
                        let a = a_row[x];
                        if a == 255 {
                            dst_row[d] = r_row[x];
                            dst_row[d + 1] = g_row[x];
                            dst_row[d + 2] = b_row[x];
                        } else {
                            dst_row[d] = composite_channel_over_white(r_row[x], a);
                            dst_row[d + 1] = composite_channel_over_white(g_row[x], a);
                            dst_row[d + 2] = composite_channel_over_white(b_row[x], a);
                        }
                        x += 1;
                    }
                }
            }
            Ok(rgb)
        }
        _ => Err(unsupported_tiff_sample_type(
            color_type,
            "native PDF fast path",
        )),
    }
}

pub(super) fn unsupported_tiff_sample_type(
    color_type: TiffColorType,
    consumer: &str,
) -> Box<dyn std::error::Error> {
    if color_type.bit_depth() != 8 {
        format!("Only 8-bit TIFF samples are supported by the {consumer}: {color_type:?}").into()
    } else {
        format!("Unsupported TIFF color type for {consumer}: {color_type:?}").into()
    }
}

/// SampleFormat 1 (unsigned integer) is the TIFF default; the 8-bit paths
/// need `DecodingResult::U8`, which signed or floating samples do not decode to.
pub(super) fn ensure_unsigned_tiff_samples<R: Read + Seek>(
    decoder: &mut Decoder<R>,
    consumer: &str,
) -> Result<()> {
    let formats = decoder
        .find_tag_unsigned_vec::<u16>(Tag::SampleFormat)?
        .unwrap_or_default();
    if formats.iter().any(|format| *format != 1) {
        return Err(
            format!("Only unsigned 8-bit TIFF samples are supported by the {consumer}").into(),
        );
    }
    Ok(())
}

#[cfg(test)]
fn build_tiff_pdf_page(
    width: u32,
    height: u32,
    dpi: (f64, f64),
    color_type: TiffColorType,
    orientation: u16,
    associated_alpha: bool,
    decoded: DecodingResult,
) -> Result<ImagePage> {
    let complete_len = match &decoded {
        DecodingResult::U8(pixels) => pixels.len(),
        _ => 0,
    };
    build_tiff_pdf_page_from_layout(
        width,
        height,
        dpi,
        color_type,
        orientation,
        associated_alpha,
        decoded,
        1,
        None,
        None,
        complete_len,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_tiff_pdf_page_from_layout(
    width: u32,
    height: u32,
    (dpi_x, dpi_y): (f64, f64),
    color_type: TiffColorType,
    orientation: u16,
    associated_alpha: bool,
    decoded: DecodingResult,
    planes: usize,
    plane_stride: Option<usize>,
    row_stride: Option<usize>,
    complete_len: usize,
    icc_profile: Option<Vec<u8>>,
) -> Result<ImagePage> {
    let pixels = match decoded {
        DecodingResult::U8(pixels) => pixels,
        _ => {
            return Err("Only 8-bit TIFF samples are supported by the native PDF fast path".into())
        }
    };

    let (source_channels, output_channels, compress_neutral_rgb_as_gray) = match color_type {
        TiffColorType::Gray(8) => (1usize, 1usize, false),
        TiffColorType::GrayA(8) => (2usize, 1usize, false),
        TiffColorType::RGB(8) => (3usize, 3usize, false),
        TiffColorType::RGBA(8) => (4usize, 3usize, true),
        _ => {
            return Err(format!(
                "Unsupported TIFF color type for native PDF fast path: {color_type:?}"
            )
            .into());
        }
    };
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or(DECODED_LEN_ERR)?;

    let opaque_pixels = if planes > 1 {
        if pixels.len() < complete_len {
            return Err(DECODED_LEN_ERR.into());
        }
        let plane_stride = plane_stride.ok_or(DECODED_LEN_ERR)?;
        let row_stride = row_stride.unwrap_or(width as usize);
        composite_planar_tiff_pixels(
            pixels,
            width as usize,
            height as usize,
            color_type,
            associated_alpha,
            planes,
            plane_stride,
            row_stride,
        )?
    } else {
        let expected_len = pixel_count
            .checked_mul(source_channels)
            .ok_or(DECODED_LEN_ERR)?;
        if pixels.len() != expected_len {
            return Err(DECODED_LEN_ERR.into());
        }
        match color_type {
            TiffColorType::GrayA(8) => {
                composite_gray_alpha_onto_white_in_place(pixels, associated_alpha)
            }
            TiffColorType::RGBA(8) => composite_rgba_onto_white_in_place(pixels, associated_alpha),
            _ => pixels,
        }
    };

    let (oriented_width, oriented_height, pixels) =
        orient_tiff_pixels(opaque_pixels, width, height, output_channels, orientation)?;
    let (colors, color_space, compressed) = if compress_neutral_rgb_as_gray
        && icc_profile.is_none()
        && is_rgb_data_grayscale(&pixels, pixel_count)
    {
        (
            1usize,
            "DeviceGray",
            deflate_up_filtered_rgb_grayscale(
                &pixels,
                oriented_width as usize,
                oriented_height as usize,
            )?,
        )
    } else {
        let color_space = if output_channels == 1 {
            "DeviceGray"
        } else {
            "DeviceRGB"
        };
        let bytes_per_row = oriented_width as usize * output_channels;
        (
            output_channels,
            color_space,
            deflate_up_filtered_slices(&pixels, bytes_per_row, oriented_height as usize)?,
        )
    };
    let decode_params = format!(
        "<< /Predictor 12 /Colors {colors} /BitsPerComponent 8 /Columns {oriented_width} >>"
    );

    Ok(ImagePage {
        width: oriented_width,
        height: oriented_height,
        dpi_x,
        dpi_y,
        color_space,
        icc_profile,
        payload: ImagePayload::RawFlate {
            data: compressed,
            decode_params,
        },
    })
}

// The IFD entry exposes its length without allocating or reading the profile.
fn tiff_profile_len<R: Read + Seek>(decoder: &mut Decoder<R>) -> u64 {
    decoder
        .image_ifd()
        .find_entry(Tag::IccProfile)
        .filter(|entry| matches!(entry.field_type(), Type::BYTE | Type::UNDEFINED))
        .map_or(0, |entry| {
            let size = entry.count();
            if (128..=MAX_TIFF_ICC_PROFILE_BYTES).contains(&size) {
                size
            } else {
                0
            }
        })
}

fn read_tiff_icc_profile<R: Read + Seek>(
    decoder: &mut Decoder<R>,
    profile_len: u64,
    color_type: TiffColorType,
) -> Option<Vec<u8>> {
    if profile_len == 0 {
        return None;
    }
    let channels = match color_type {
        TiffColorType::Gray(_) | TiffColorType::GrayA(_) => 1,
        TiffColorType::RGB(_) | TiffColorType::RGBA(_) => 3,
        _ => return None,
    };
    let mut profile = vec![0; profile_len as usize];
    let read = decoder
        .image_ifd()
        .find_tag_bytes(Tag::IccProfile, &mut profile, 0)
        .ok()??;
    (read == profile.len()
        && icc_profile_matches_channels(&profile, channels)
        && has_bounded_icc_tag_table(&profile))
    .then_some(profile)
}

// A channel-matched ICC header is insufficient: a truncated or out-of-bounds tag
// table must not replace the TIFF's ordinary color space. Tags may share data
// (including optimized profiles), so validate only the table and each range.
fn has_bounded_icc_tag_table(profile: &[u8]) -> bool {
    let word = |at: usize| -> Option<usize> {
        Some(u32::from_be_bytes(profile.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize)
    };
    let Some(declared) = word(0) else {
        return false;
    };
    let Some(table_end) = word(128).and_then(|count| count.checked_mul(12)?.checked_add(132))
    else {
        return false;
    };
    if table_end == 132 || table_end > declared || declared > profile.len() {
        return false;
    }
    profile[132..table_end].chunks_exact(12).all(|entry| {
        let offset = u32::from_be_bytes(entry[4..8].try_into().unwrap()) as usize;
        let size = u32::from_be_bytes(entry[8..12].try_into().unwrap()) as usize;
        offset >= table_end
            && size >= 8
            && offset.checked_add(size).is_some_and(|end| end <= declared)
    })
}

fn read_tiff_orientation<R: Read + Seek>(decoder: &mut Decoder<R>) -> u16 {
    decoder
        .find_tag_unsigned::<u16>(Tag::Orientation)
        .ok()
        .flatten()
        .filter(|orientation| (1..=8).contains(orientation))
        .unwrap_or(1)
}

fn swaps_tiff_axes(orientation: u16) -> bool {
    matches!(orientation, 5..=8)
}

/// The source pixel shown at `(x, y)` of a frame displayed with `orientation`.
#[cfg(test)]
fn tiff_orientation_source(
    orientation: u16,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> (usize, usize) {
    match orientation {
        2 => (width - 1 - x, y),
        3 => (width - 1 - x, height - 1 - y),
        4 => (x, height - 1 - y),
        5 => (y, x),
        6 => (y, height - 1 - x),
        7 => (width - 1 - y, height - 1 - x),
        8 => (width - 1 - y, x),
        _ => (x, y),
    }
}

fn orient_pixels_const<const C: usize>(
    pixels: &[u8],
    oriented: &mut [u8],
    w: usize,
    h: usize,
    orientation: u16,
) {
    const TILE: usize = 32;
    let row_bytes = w * C;
    match orientation {
        2 => {
            for y in 0..h {
                let src = &pixels[y * row_bytes..(y + 1) * row_bytes];
                let dst = &mut oriented[y * row_bytes..(y + 1) * row_bytes];
                if C == 1 {
                    dst.copy_from_slice(src);
                    dst.reverse();
                } else {
                    for (d, s) in dst.chunks_exact_mut(C).zip(src.chunks_exact(C).rev()) {
                        d.copy_from_slice(s);
                    }
                }
            }
        }
        3 => {
            for y in 0..h {
                let src = &pixels[(h - 1 - y) * row_bytes..(h - y) * row_bytes];
                let dst = &mut oriented[y * row_bytes..(y + 1) * row_bytes];
                if C == 1 {
                    dst.copy_from_slice(src);
                    dst.reverse();
                } else {
                    for (d, s) in dst.chunks_exact_mut(C).zip(src.chunks_exact(C).rev()) {
                        d.copy_from_slice(s);
                    }
                }
            }
        }
        4 => {
            for y in 0..h {
                let src = &pixels[(h - 1 - y) * row_bytes..(h - y) * row_bytes];
                let dst = &mut oriented[y * row_bytes..(y + 1) * row_bytes];
                dst.copy_from_slice(src);
            }
        }
        5 => {
            // dst(x, y) = src(y, x), dst_w = h, dst_h = w
            for by in (0..w).step_by(TILE) {
                let y_end = (by + TILE).min(w);
                for bx in (0..h).step_by(TILE) {
                    let x_end = (bx + TILE).min(h);
                    for y in by..y_end {
                        let dst_row = y * h;
                        for x in bx..x_end {
                            let s = (x * w + y) * C;
                            let d = (dst_row + x) * C;
                            oriented[d..d + C].copy_from_slice(&pixels[s..s + C]);
                        }
                    }
                }
            }
        }
        6 => {
            // dst(x, y) = src(y, h - 1 - x), dst_w = h, dst_h = w
            for by in (0..w).step_by(TILE) {
                let y_end = (by + TILE).min(w);
                for bx in (0..h).step_by(TILE) {
                    let x_end = (bx + TILE).min(h);
                    for y in by..y_end {
                        let dst_row = y * h;
                        for x in bx..x_end {
                            let s = ((h - 1 - x) * w + y) * C;
                            let d = (dst_row + x) * C;
                            oriented[d..d + C].copy_from_slice(&pixels[s..s + C]);
                        }
                    }
                }
            }
        }
        7 => {
            // dst(x, y) = src(w - 1 - y, h - 1 - x), dst_w = h, dst_h = w
            for by in (0..w).step_by(TILE) {
                let y_end = (by + TILE).min(w);
                for bx in (0..h).step_by(TILE) {
                    let x_end = (bx + TILE).min(h);
                    for y in by..y_end {
                        let dst_row = y * h;
                        let sy = w - 1 - y;
                        for x in bx..x_end {
                            let s = ((h - 1 - x) * w + sy) * C;
                            let d = (dst_row + x) * C;
                            oriented[d..d + C].copy_from_slice(&pixels[s..s + C]);
                        }
                    }
                }
            }
        }
        8 => {
            // dst(x, y) = src(w - 1 - y, x), dst_w = h, dst_h = w
            for by in (0..w).step_by(TILE) {
                let y_end = (by + TILE).min(w);
                for bx in (0..h).step_by(TILE) {
                    let x_end = (bx + TILE).min(h);
                    for y in by..y_end {
                        let dst_row = y * h;
                        let sy = w - 1 - y;
                        for x in bx..x_end {
                            let s = (x * w + sy) * C;
                            let d = (dst_row + x) * C;
                            oriented[d..d + C].copy_from_slice(&pixels[s..s + C]);
                        }
                    }
                }
            }
        }
        _ => oriented.copy_from_slice(pixels),
    }
}

fn orient_tiff_pixels(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    channels: usize,
    orientation: u16,
) -> Result<(u32, u32, Vec<u8>)> {
    if orientation == 1 {
        return Ok((width, height, pixels));
    }
    let swaps_axes = swaps_tiff_axes(orientation);
    let oriented_width = if swaps_axes { height } else { width };
    let oriented_height = if swaps_axes { width } else { height };
    let output_len = (oriented_width as usize)
        .checked_mul(oriented_height as usize)
        .and_then(|value| value.checked_mul(channels))
        .ok_or("TIFF orientation output is too large")?;
    let mut oriented = vec![0; output_len];
    let w = width as usize;
    let h = height as usize;
    match channels {
        1 => orient_pixels_const::<1>(&pixels, &mut oriented, w, h, orientation),
        3 => orient_pixels_const::<3>(&pixels, &mut oriented, w, h, orientation),
        _ => {
            for y in 0..oriented_height as usize {
                for x in 0..oriented_width as usize {
                    let (source_x, source_y) = match orientation {
                        2 => (w - 1 - x, y),
                        3 => (w - 1 - x, h - 1 - y),
                        4 => (x, h - 1 - y),
                        5 => (y, x),
                        6 => (y, h - 1 - x),
                        7 => (w - 1 - y, h - 1 - x),
                        8 => (w - 1 - y, x),
                        _ => (x, y),
                    };
                    let source_offset = (source_y * w + source_x) * channels;
                    let target_offset = (y * oriented_width as usize + x) * channels;
                    oriented[target_offset..target_offset + channels]
                        .copy_from_slice(&pixels[source_offset..source_offset + channels]);
                }
            }
        }
    }
    Ok((oriented_width, oriented_height, oriented))
}

/// Keep fractional density until PDF layout. An axis that would round to zero
/// still falls back to the other axis, as for a missing resolution tag.
fn read_tiff_dpi_axes<R: Read + Seek>(
    decoder: &mut Decoder<R>,
    orientation: u16,
    nominal: f64,
) -> Option<(f64, f64)> {
    // TIFF 6.0 defaults an omitted ResolutionUnit to inches.
    let unit = decoder.find_tag_unsigned::<u16>(Tag::ResolutionUnit).ok()?;
    let scale = match unit {
        Some(1 | 2) | None => 1.0,
        Some(3) => CM_PER_INCH,
        _ => return None,
    };
    let mut resolution = |tag| {
        decoder
            .find_tag(tag)
            .ok()
            .flatten()
            .and_then(tiff_resolution_value_to_f64)
            .map(|v| v * scale)
            .filter(|v| *v > 0.0 && (unit == Some(1) || (0.5..=f64::from(u32::MAX)).contains(v)))
    };
    let x = resolution(Tag::XResolution);
    let y = resolution(Tag::YResolution);
    let (x, y) = if unit == Some(1) {
        let ratio = x? / y?;
        if !(0.05..=20.0).contains(&ratio) {
            return None;
        }
        (nominal * ratio, nominal)
    } else {
        (x.or(y)?, y.or(x)?)
    };
    if swaps_tiff_axes(orientation) {
        Some((y, x))
    } else {
        Some((x, y))
    }
}

/// Reads a 1-bit frame as PBM rows, in which a set bit is a black pixel.
fn read_tiff_bilevel_frame<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    width: u32,
    height: u32,
) -> Result<PbmP4Image> {
    let row_stride = (width as usize).div_ceil(8);
    let bitmap_len = row_stride
        .checked_mul(height as usize)
        .ok_or("TIFF frame is too large")?;
    let compression = decoder
        .find_tag_unsigned::<u16>(Tag::Compression)?
        .unwrap_or(1);
    let bitmap = if matches!(compression, 2..=4) {
        // A CCITT-coded bit is set where the code says black. With
        // BlackIsZero a set sample is white, so those frames are inverted.
        let mut bitmap = read_tiff_ccitt_rows(decoder, width, height, compression, row_stride)?;
        if decoder.find_tag_unsigned::<u16>(Tag::PhotometricInterpretation)? == Some(1) {
            bitmap.iter_mut().for_each(|byte| *byte = !*byte);
        }
        bitmap
    } else {
        // The decoder hands 1-bit samples over as BlackIsZero for either
        // interpretation, so a clear bit is a black pixel.
        // SAFETY(bounds): caller validated `assert_pixel_limit`, `Gray(1)` color type,
        // and reserved `PipelineBudget` for this bilevel frame before calling.
        #[allow(clippy::disallowed_methods)]
        let DecodingResult::U8(mut samples) = decoder.read_image()?
        else {
            return Err("Decoded 1-bit TIFF samples are not bytes".into());
        };
        samples.iter_mut().for_each(|byte| *byte = !*byte);
        samples
    };
    if bitmap.len() != bitmap_len {
        return Err("Decoded 1-bit TIFF payload length does not match image dimensions".into());
    }
    Ok(PbmP4Image {
        width,
        height,
        row_stride,
        bitmap,
    })
}

/// Decodes the strips of a CCITT Modified Huffman, Group 3 (T4Options bit 0:
/// two-dimensional) or Group 4 frame. FillOrder 2 strips store each byte's
/// bits reversed.
fn read_tiff_ccitt_rows<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    width: u32,
    height: u32,
    compression: u16,
    row_stride: usize,
) -> Result<Vec<u8>> {
    if decoder.get_chunk_type() != ChunkType::Strip {
        return Err("Tiled CCITT TIFF frames are not supported".into());
    }
    let offsets = decoder.get_tag_u64_vec(Tag::StripOffsets)?;
    let byte_counts = decoder.get_tag_u64_vec(Tag::StripByteCounts)?;
    let rows_per_strip = decoder
        .find_tag_unsigned::<u32>(Tag::RowsPerStrip)?
        .unwrap_or(u32::MAX)
        .clamp(1, height.max(1)) as usize;
    let reversed_bits = decoder.find_tag_unsigned::<u16>(Tag::FillOrder)? == Some(2);
    let two_dimensional = decoder
        .find_tag_unsigned::<u32>(Tag::Unknown(T4_OPTIONS_TAG))?
        .unwrap_or(0)
        & 1
        != 0;
    let strips = (height as usize).div_ceil(rows_per_strip);
    if offsets.len() < strips || byte_counts.len() < strips {
        return Err("CCITT TIFF frame is missing strip offsets".into());
    }

    let mut bitmap = vec![0u8; row_stride * height as usize];
    let mut strip_buf = Vec::new();
    for (strip, rows) in bitmap.chunks_mut(rows_per_strip * row_stride).enumerate() {
        let reader = decoder.inner();
        reader.seek(SeekFrom::Start(offsets[strip]))?;
        strip_buf.clear();
        reader
            .by_ref()
            .take(byte_counts[strip])
            .read_to_end(&mut strip_buf)?;
        if reversed_bits {
            for byte in &mut strip_buf {
                *byte = byte.reverse_bits();
            }
        }
        match compression {
            2 => decode_modified_huffman_rows(
                strip_buf.iter().copied().map(Ok),
                width,
                row_stride,
                rows,
            )?,
            3 => decode_g3_rows(
                strip_buf.iter().copied().map(Ok),
                width,
                two_dimensional,
                row_stride,
                rows,
            )?,
            _ => decode_g4_rows_slice(&strip_buf, width, row_stride, rows)?,
        }
    }
    Ok(bitmap)
}

#[inline(always)]
fn transpose_8x8_bits(mut x: u64) -> u64 {
    let t = (x ^ (x >> 7)) & 0x00aa_00aa_00aa_00aau64;
    x ^= t ^ (t << 7);
    let t = (x ^ (x >> 14)) & 0x0000_cccc_0000_ccccu64;
    x ^= t ^ (t << 14);
    let t = (x ^ (x >> 28)) & 0x0000_0000_f0f0_f0f0u64;
    x ^= t ^ (t << 28);
    x
}

#[inline]
fn flip_bilevel_row_horiz(src: &[u8], dst: &mut [u8], width: usize) {
    let stride = src.len();
    debug_assert_eq!(dst.len(), stride);
    if stride == 0 {
        return;
    }
    let pad = (8 - (width % 8)) % 8;
    if pad == 0 {
        for i in 0..stride {
            dst[i] = src[stride - 1 - i].reverse_bits();
        }
    } else {
        let shift_r = 8 - pad;
        for i in 0..stride - 1 {
            let hi = src[stride - 1 - i].reverse_bits();
            let lo = src[stride - 2 - i].reverse_bits();
            dst[i] = (hi << pad) | (lo >> shift_r);
        }
        dst[stride - 1] = src[0].reverse_bits() << pad;
    }
}

fn transpose_bilevel_bitmap(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    flip_dst_y: bool,
) {
    // dst has dimensions (src_h x src_w):
    // flip_dst_y == false => dst(x, y) = src(y, x)           (Orientation 5)
    // flip_dst_y == true  => dst(x, y) = src(src_w - 1 - y, x) (Orientation 8)
    let full_bx = src_h / 8;
    let full_by = src_w / 8;
    const TILE_BLOCKS: usize = 8; // 64x64 pixel tiles

    for ty in (0..full_by).step_by(TILE_BLOCKS) {
        let ty_end = (ty + TILE_BLOCKS).min(full_by);
        for tx in (0..full_bx).step_by(TILE_BLOCKS) {
            let tx_end = (tx + TILE_BLOCKS).min(full_bx);
            for by in ty..ty_end {
                for bx in tx..tx_end {
                    let base_sy = bx * 8;
                    let packed = u64::from_be_bytes([
                        src[base_sy * src_stride + by],
                        src[(base_sy + 1) * src_stride + by],
                        src[(base_sy + 2) * src_stride + by],
                        src[(base_sy + 3) * src_stride + by],
                        src[(base_sy + 4) * src_stride + by],
                        src[(base_sy + 5) * src_stride + by],
                        src[(base_sy + 6) * src_stride + by],
                        src[(base_sy + 7) * src_stride + by],
                    ]);
                    let transposed = transpose_8x8_bits(packed).to_be_bytes();
                    let base_y = by * 8;
                    if !flip_dst_y {
                        for (c, &byte) in transposed.iter().enumerate() {
                            dst[(base_y + c) * dst_stride + bx] = byte;
                        }
                    } else {
                        for (c, &byte) in transposed.iter().enumerate() {
                            let dst_y = src_w - 1 - (base_y + c);
                            dst[dst_y * dst_stride + bx] = byte;
                        }
                    }
                }
            }
        }
    }

    // Right edge tail: x in (full_bx * 8)..src_h, all y in 0..src_w.
    for x in (full_bx * 8)..src_h {
        let src_row = &src[x * src_stride..(x + 1) * src_stride];
        let dst_byte = x / 8;
        let dst_mask = 0x80u8 >> (x % 8);
        for y in 0..src_w {
            if src_row[y / 8] & (0x80 >> (y % 8)) != 0 {
                let dst_y = if flip_dst_y { src_w - 1 - y } else { y };
                dst[dst_y * dst_stride + dst_byte] |= dst_mask;
            }
        }
    }

    // Bottom edge tail: y in (full_by * 8)..src_w, x in 0..(full_bx * 8).
    let full_x = full_bx * 8;
    for y in (full_by * 8)..src_w {
        let src_byte = y / 8;
        let src_mask = 0x80u8 >> (y % 8);
        let dst_y = if flip_dst_y { src_w - 1 - y } else { y };
        let dst_row = &mut dst[dst_y * dst_stride..(dst_y + 1) * dst_stride];
        for x in 0..full_x {
            if src[x * src_stride + src_byte] & src_mask != 0 {
                dst_row[x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
}

fn orient_tiff_bilevel(image: PbmP4Image, orientation: u16) -> Result<PbmP4Image> {
    if orientation == 1 {
        return Ok(image);
    }
    let (width, height) = (image.width as usize, image.height as usize);
    let (oriented_width, oriented_height) = if swaps_tiff_axes(orientation) {
        (image.height, image.width)
    } else {
        (image.width, image.height)
    };
    let row_stride = (oriented_width as usize).div_ceil(8);
    let mut bitmap = vec![
        0u8;
        row_stride
            .checked_mul(oriented_height as usize)
            .ok_or("TIFF orientation output is too large")?
    ];
    match orientation {
        2 => {
            for y in 0..height {
                let src = &image.bitmap[y * image.row_stride..(y + 1) * image.row_stride];
                let dst = &mut bitmap[y * row_stride..(y + 1) * row_stride];
                flip_bilevel_row_horiz(src, dst, width);
            }
        }
        3 => {
            for y in 0..height {
                let sy = height - 1 - y;
                let src = &image.bitmap[sy * image.row_stride..(sy + 1) * image.row_stride];
                let dst = &mut bitmap[y * row_stride..(y + 1) * row_stride];
                flip_bilevel_row_horiz(src, dst, width);
            }
        }
        4 => {
            let tail_mask = if width % 8 == 0 {
                0xFFu8
            } else {
                0xFFu8 << (8 - (width % 8))
            };
            for y in 0..height {
                let sy = height - 1 - y;
                let src = &image.bitmap[sy * image.row_stride..(sy + 1) * image.row_stride];
                let dst = &mut bitmap[y * row_stride..(y + 1) * row_stride];
                dst.copy_from_slice(src);
                if let Some(last) = dst.last_mut() {
                    *last &= tail_mask;
                }
            }
        }
        5 | 8 => {
            transpose_bilevel_bitmap(
                &image.bitmap,
                width,
                height,
                image.row_stride,
                &mut bitmap,
                row_stride,
                orientation == 8,
            );
        }
        6 | 7 => {
            transpose_bilevel_bitmap(
                &image.bitmap,
                width,
                height,
                image.row_stride,
                &mut bitmap,
                row_stride,
                orientation == 7,
            );
            let mut row_buf = vec![0u8; row_stride];
            for row in bitmap.chunks_exact_mut(row_stride) {
                row_buf.copy_from_slice(row);
                flip_bilevel_row_horiz(&row_buf, row, oriented_width as usize);
            }
        }
        _ => bitmap.copy_from_slice(&image.bitmap),
    }
    Ok(PbmP4Image {
        width: oriented_width,
        height: oriented_height,
        row_stride,
        bitmap,
    })
}

fn tiff_resolution_value_to_f64(value: TiffIfdValue) -> Option<f64> {
    match value {
        TiffIfdValue::Byte(value) => Some(f64::from(value)),
        TiffIfdValue::Short(value) => Some(f64::from(value)),
        TiffIfdValue::Unsigned(value) => Some(f64::from(value)),
        TiffIfdValue::Float(value) => Some(f64::from(value)),
        TiffIfdValue::Double(value) => Some(value),
        TiffIfdValue::Rational(numerator, denominator) if denominator > 0 => {
            Some(f64::from(numerator) / f64::from(denominator))
        }
        TiffIfdValue::List(values) => values
            .into_iter()
            .next()
            .and_then(tiff_resolution_value_to_f64),
        _ => None,
    }
}

#[cfg(test)]
mod export;
#[cfg(test)]
pub(crate) use export::{combine_tiff_pages, combine_tiff_pages_with_limits};

#[cfg(test)]
mod tests;
