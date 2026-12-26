use std::{
    fs::File,
    io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write},
    num::NonZeroUsize,
};

use tiff::{
    decoder::{ifd::Value as TiffIfdValue, ChunkType, Decoder, DecodingResult, Limits},
    tags::{Tag, Type},
    ColorType as TiffColorType,
};

use evb_image_codecs::{
    ccitt::{
        decode_g3_rows, decode_g4_rows_slice, decode_g4_rows_stream, decode_modified_huffman_rows,
    },
    composite_channel_over_white, composite_rgba_in_place_over_white, CM_PER_INCH,
};

use crate::{
    bilevel_image_page,
    flate::{deflate_up_filtered_rgb_grayscale, deflate_up_filtered_slices},
    image::{assert_pixel_limit, icc_profile_matches_channels},
    netpbm::{is_rgb_data_grayscale, PbmP4Image},
    pdf::{
        spill_tiff_bilevel_payload, ImagePage, ImagePayload, StreamData, StreamedTiffPage,
        TiffAlpha, TiffColorSpace, TiffStreamCodec,
    },
    Result, DEFAULT_DPI,
};

/// T4Options, which says whether Group 3 rows may be two-dimensional.
const T4_OPTIONS_TAG: u16 = 292;
const MAX_TIFF_ICC_PROFILE_BYTES: u64 = 16 * 1024 * 1024;

/// Default frame ceiling for multipage TIFFs, matching the path-backed PDF page ceiling.
pub const DEFAULT_MAX_TIFF_FRAMES: usize = 200_000;

/// One bounded source window. Logical seeks (including length queries) do not
/// discard nearby bytes. TIFF walks IFDs and strip tables with many small seeks.
const TIFF_READ_BLOCK: usize = 64 * 1024;

pub(crate) struct TiffReader<R> {
    inner: R,
    len: u64,
    position: u64,
    block_start: u64,
    valid: usize,
    block: Vec<u8>,
}

impl<R: Read + Seek> TiffReader<R> {
    fn new(mut inner: R) -> std::io::Result<Self> {
        let len = inner.seek(SeekFrom::End(0))?;
        Ok(Self {
            inner,
            len,
            position: 0,
            block_start: 0,
            valid: 0,
            block: vec![0; TIFF_READ_BLOCK],
        })
    }
    fn cached_remaining(&self) -> usize {
        usize::try_from(self.position.saturating_sub(self.block_start))
            .ok()
            .filter(|_| self.position >= self.block_start)
            .map_or(0, |offset| self.valid.saturating_sub(offset))
    }
}
impl<R: Read + Seek> Read for TiffReader<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() || self.position >= self.len {
            return Ok(0);
        }
        // Large strip reads already own their bounded destination. Avoid an
        // intermediate cache copy unless the requested prefix is resident.
        if out.len() >= TIFF_READ_BLOCK && self.cached_remaining() == 0 {
            self.inner.seek(SeekFrom::Start(self.position))?;
            let n = out
                .len()
                .min(usize::try_from(self.len - self.position).unwrap_or(usize::MAX));
            let read = self.inner.read(&mut out[..n])?;
            self.position += read as u64;
            return Ok(read);
        }
        let source = self.fill_buf()?;
        let n = out.len().min(source.len());
        out[..n].copy_from_slice(&source[..n]);
        self.consume(n);
        Ok(n)
    }
}
impl<R: Read + Seek> BufRead for TiffReader<R> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.position >= self.len {
            return Ok(&[]);
        }
        if self.cached_remaining() == 0 {
            let start = self.position / (TIFF_READ_BLOCK as u64) * (TIFF_READ_BLOCK as u64);
            let n = usize::try_from((self.len - start).min(TIFF_READ_BLOCK as u64))
                .expect("bounded TIFF window");
            self.valid = 0;
            self.inner.seek(SeekFrom::Start(start))?;
            self.inner.read_exact(&mut self.block[..n])?;
            self.block_start = start;
            self.valid = n;
        }
        let at = (self.position - self.block_start) as usize;
        Ok(&self.block[at..self.valid])
    }
    fn consume(&mut self, amount: usize) {
        self.position += amount.min(self.cached_remaining()) as u64;
    }
}
impl<R: Read + Seek> Seek for TiffReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.position = match pos {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        }
        .ok_or(std::io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

/// TIFF 0.11 reads the first directory's values in Decoder::new, before
/// with_limits is available. Inspect the counts in the same read window first.
struct TiffHeader {
    little: bool,
    big: bool,
    first: u64,
}

impl TiffHeader {
    fn read(reader: &mut impl Read) -> Result<Self> {
        let mut order = [0; 2];
        reader.read_exact(&mut order)?;
        let mut header = Self {
            little: match &order {
                b"II" => true,
                b"MM" => false,
                _ => return Err("Invalid TIFF byte order".into()),
            },
            big: false,
            first: 0,
        };
        match header.number(reader, 2)? {
            42 => (),
            43 if header.number(reader, 2)? == 8 && header.number(reader, 2)? == 0 => {
                header.big = true
            }
            _ => return Err("Invalid TIFF header".into()),
        }
        let (_, _, offset_size) = header.sizes();
        header.first = header.number(reader, offset_size)?;
        Ok(header)
    }

    fn sizes(&self) -> (usize, u64, usize) {
        // Directory count, entry and offset, in bytes.
        if self.big {
            (8, 20, 8)
        } else {
            (2, 12, 4)
        }
    }

    fn number(&self, reader: &mut impl Read, size: usize) -> std::io::Result<u64> {
        let mut buf = [0; 8];
        if self.little {
            reader.read_exact(&mut buf[..size])?;
            Ok(u64::from_le_bytes(buf))
        } else {
            reader.read_exact(&mut buf[8 - size..])?;
            Ok(u64::from_be_bytes(buf))
        }
    }

    fn check_tags(&self, reader: &mut (impl Read + Seek), offset: u64, limit: u64) -> Result<u64> {
        reader.seek(SeekFrom::Start(offset))?;
        let (count_size, _, offset_size) = self.sizes();
        let count = self.number(reader, count_size)?;
        // Reserve a quarter for each of the old and new directory trees
        // and their decoded arrays (at most u64 per item). The other half
        // covers the temporary Vec<Value> used to read one tag at a time.
        let mut retained = count.saturating_mul(128);
        let mut scratch = 0;
        if retained > limit / 4 {
            return Err(crate::too_large_error(
                "TIFF directory exceeds memory budget",
            ));
        }
        for _ in 0..count {
            let tag = Tag::from_u16_exhaustive(self.number(reader, 2)? as u16);
            let kind = self.number(reader, 2)? as u16;
            if self.big && Type::from_u16(kind).is_none() {
                // The decoder skips a classic 12-byte entry for an unknown type.
                return Err("Unknown BigTIFF field type".into());
            }
            let values = self.number(reader, offset_size)?;
            self.number(reader, offset_size)?;
            match tag {
                Tag::StripOffsets
                | Tag::StripByteCounts
                | Tag::TileOffsets
                | Tag::TileByteCounts
                | Tag::ImageWidth
                | Tag::ImageLength
                | Tag::TileWidth
                | Tag::TileLength
                | Tag::RowsPerStrip
                | Tag::Compression
                | Tag::PhotometricInterpretation
                | Tag::SamplesPerPixel
                | Tag::ExtraSamples
                | Tag::BitsPerSample
                | Tag::SampleFormat
                | Tag::Predictor
                | Tag::PlanarConfiguration
                | Tag::ChromaSubsampling
                | Tag::JPEGTables
                | Tag::FillOrder
                | Tag::Orientation
                | Tag::XResolution
                | Tag::YResolution
                | Tag::ResolutionUnit => {
                    retained = retained.saturating_add(values.saturating_mul(8));
                    scratch = scratch
                        .max(values.saturating_mul(std::mem::size_of::<TiffIfdValue>() as u64));
                    if retained > limit / 4 || scratch > limit / 2 {
                        return Err(crate::too_large_error(
                            "TIFF tag values exceed memory budget",
                        ));
                    }
                }
                _ => (),
            }
        }
        Ok((retained * 4).max(scratch * 2))
    }
}

pub(crate) fn job_tiff_limits(limit: u64) -> Limits {
    let mut limits = Limits::default();
    let bytes = usize::try_from(limit).unwrap_or(usize::MAX);
    limits.decoding_buffer_size = limits.decoding_buffer_size.min(bytes);
    limits.intermediate_buffer_size = limits.intermediate_buffer_size.min(bytes);
    limits
}

fn checked_tiff_input<R: Read + Seek>(
    reader: R,
    limit: u64,
) -> Result<(TiffHeader, TiffReader<R>, u64)> {
    let mut input = TiffReader::new(reader)?;
    let header = TiffHeader::read(&mut input)?;
    let first_peak = header.check_tags(&mut input, header.first, limit)?;
    input.rewind()?;
    Ok((header, input, first_peak))
}

pub(crate) fn job_tiff_decoder<R: Read + Seek>(
    reader: R,
    limit: u64,
) -> Result<Decoder<TiffReader<R>>> {
    let (_, input, _) = checked_tiff_input(reader, limit)?;
    Ok(Decoder::new(input)?)
}

/// Walks the TIFF/BigTIFF IFD offset chain before decoding to reject cyclic IFDs
/// immediately and enforce `max_tiff_frames` without decoding a single frame.
fn verify_tiff_ifd_chain<R: Read + Seek>(
    reader: &mut R,
    source_label: &str,
    max_tiff_frames: usize,
) -> Result<()> {
    verify_tiff_ifd_chain_progress(
        reader,
        source_label,
        max_tiff_frames,
        false,
        |_| {},
        || Ok(()),
    )
}

fn verify_tiff_ifd_chain_progress<R: Read + Seek>(
    reader: &mut R,
    source_label: &str,
    max_tiff_frames: usize,
    strict: bool,
    mut on_frame: impl FnMut(usize),
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<()> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let Ok(header) = TiffHeader::read(reader) else {
        reader.rewind()?;
        return Ok(());
    };
    let (count_size, entry_size, offset_size) = header.sizes();
    let mut next_ifd = header.first;
    let mut seen = std::collections::HashSet::new();
    let mut frames = 0usize;
    // Legacy direct readers still let their decoder diagnose a truncated
    // directory; job preflight must reject a known nonzero malformed link
    // before any frame can be silently omitted or progress miscounted.
    macro_rules! malformed_ifd {
        () => {{
            if strict {
                return Err(
                    format!("TIFF contains a truncated or invalid IFD: {source_label}").into(),
                );
            }
            break;
        }};
    }
    while next_ifd != 0 {
        on_frame(frames);
        cancel()?;
        if !seen.insert(next_ifd) {
            return Err(format!("TIFF contains a cyclic IFD chain: {source_label}").into());
        }
        frames += 1;
        if frames > max_tiff_frames {
            return Err(
                format!("TIFF frame count is capped at {max_tiff_frames}: {source_label}").into(),
            );
        }
        if next_ifd >= file_len || reader.seek(SeekFrom::Start(next_ifd)).is_err() {
            malformed_ifd!();
        }
        let Ok(count) = header.number(reader, count_size) else {
            malformed_ifd!();
        };
        let Some(next_pos) = count
            .checked_mul(entry_size)
            .and_then(|bytes| next_ifd.checked_add(bytes))
            .and_then(|pos| pos.checked_add(count_size as u64))
        else {
            malformed_ifd!();
        };
        if next_pos >= file_len || reader.seek(SeekFrom::Start(next_pos)).is_err() {
            malformed_ifd!();
        }
        let Ok(offset) = header.number(reader, offset_size) else {
            malformed_ifd!();
        };
        next_ifd = offset;
    }
    reader.seek(SeekFrom::Start(0))?;
    Ok(())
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
    visit_tiff_pdf_pages_from_file(
        File::open(path)?,
        &path.display().to_string(),
        max_pixels,
        default_dpi,
        max_tiff_frames,
        on_page,
    )
}

#[cfg(test)]
pub(crate) fn visit_tiff_pdf_pages_from_file(
    file: File,
    source_label: &str,
    max_pixels: u64,
    default_dpi: Option<u32>,
    max_tiff_frames: usize,
    on_page: impl FnMut(ImagePage) -> Result<()>,
) -> Result<usize> {
    visit_tiff_pdf_pages_from_file_budgeted(
        file,
        source_label,
        max_pixels,
        default_dpi,
        max_tiff_frames,
        None,
        on_page,
    )
}

pub(crate) fn visit_tiff_pdf_pages_from_file_budgeted(
    file: File,
    source_label: &str,
    max_pixels: u64,
    default_dpi: Option<u32>,
    max_tiff_frames: usize,
    budget: Option<TiffBudget<'_, '_>>,
    on_page: impl FnMut(ImagePage) -> Result<()>,
) -> Result<usize> {
    visit_tiff_pdf_pages_from_reader(
        file,
        source_label,
        max_pixels,
        default_dpi,
        max_tiff_frames,
        budget,
        on_page,
    )
}

/// `flate2::zio::Writer::new` (`flate2 1.1.10`) allocates a dedicated 32 KiB
/// staging buffer alongside the output `Vec<u8>`.
const FLATE_WRITER_STAGING_BYTES: u64 = 32 * 1024;
/// Pinned `zlib-rs` deflate backend state allocated at `ZlibEncoder`
/// construction (~379,968 bytes across compression levels, rounded up with
/// headroom).
const FLATE_BACKEND_STATE_BYTES: u64 = 384 * 1024;
/// Combined fixed heap allocation of a live `flate2::write::ZlibEncoder`
/// (`32 KiB` staging buffer + `384 KiB` `zlib-rs` backend state = `416 KiB`).
const FLATE_ENCODER_FIXED_OVERHEAD_BYTES: u64 =
    FLATE_WRITER_STAGING_BYTES + FLATE_BACKEND_STATE_BYTES;

/// Peak heap `deflate_up_filtered_slices` holds beyond its source raster
/// while encoding `rows` rows of `bytes_per_row` bytes: the filter-row scratch
/// buffer (`bytes_per_row + 1`), the live `flate2` + `zlib-rs` encoder
/// (`FLATE_ENCODER_FIXED_OVERHEAD_BYTES`), and the output `Vec<u8>`, which
/// grows by doubling up to twice the worst-case stream before `finish()` and
/// `shrink_to_fit()`.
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

fn flate_worst_case_overhead(raw_bytes: u64) -> u64 {
    // RFC 1950 zlib header/trailer (6 bytes) + RFC 1951 stored-block framing
    // (5 bytes per 65,535-byte block; conservatively per 16 KiB) + margin.
    raw_bytes
        .div_ceil(16_384)
        .saturating_mul(5)
        .saturating_add(64)
}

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
pub(crate) fn estimate_tiff_pdf_frame_peak_bytes(
    width: u32,
    height: u32,
    color_type: TiffColorType,
    orientation: u16,
) -> u64 {
    estimate_tiff_pdf_frame_peak_bytes_for_layout(width, height, color_type, orientation, false)
}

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
    let mut decoder = Decoder::new(BufReader::with_capacity(256 * 1024, reader))?;
    let mut page_count = 0;

    loop {
        if page_count >= max_tiff_frames {
            return Err(format!(
                "TIFF frame count is capped at {max_tiff_frames}: {}",
                source_label,
            )
            .into());
        }

        let (width, height) = decoder.dimensions()?;
        #[cfg(not(target_family = "wasm"))]
        let orientation = read_tiff_orientation(&mut decoder);
        let color_type = resolve_tiff_pdf_color_type(&mut decoder)?;
        assert_pixel_limit(width, height, frame_pixel_limit(color_type, max_pixels))
            .map_err(|err| crate::too_large_error(format!("{source_label}: {err}")))?;
        #[cfg(not(target_family = "wasm"))]
        let is_planar = is_tiff_planar(&mut decoder);
        #[cfg(not(target_family = "wasm"))]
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
        let (page, returned_decoder) =
            decode_tiff_pdf_frame(decoder, source_label, max_pixels, default_dpi)?;
        decoder = returned_decoder;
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
        decoder.next_image()?;
    }

    if page_count == 0 {
        return Err(format!("No decodable TIFF pages found in {source_label}").into());
    }

    Ok(page_count)
}

pub(crate) fn decode_tiff_pdf_frame<R: BufRead + Seek>(
    mut decoder: Decoder<R>,
    source_label: &str,
    max_pixels: u64,
    default_dpi: Option<u32>,
) -> Result<(ImagePage, Decoder<R>)> {
    let (width, height) = decoder.dimensions()?;
    let orientation = read_tiff_orientation(&mut decoder);
    let (dpi_x, dpi_y) = read_tiff_dpi_axes(&mut decoder)
        .unwrap_or_else(|| default_dpi.map_or((DEFAULT_DPI, DEFAULT_DPI), |dpi| (dpi, dpi)));
    let color_type = resolve_tiff_pdf_color_type(&mut decoder)?;
    assert_pixel_limit(width, height, frame_pixel_limit(color_type, max_pixels))
        .map_err(|err| crate::too_large_error(format!("{source_label}: {err}")))?;
    let is_planar = is_tiff_planar(&mut decoder);
    let associated_alpha = matches!(color_type, TiffColorType::GrayA(8) | TiffColorType::RGBA(8))
        && read_tiff_associated_alpha(&mut decoder)?;
    let profile_len = tiff_profile_len(&mut decoder);
    let profile = read_tiff_icc_profile(&mut decoder, profile_len, color_type);
    let page = if color_type == TiffColorType::Gray(1) {
        let image = orient_tiff_bilevel(
            read_tiff_bilevel_frame(&mut decoder, width, height)?,
            orientation,
        )?;
        let mut page = bilevel_image_page(image, dpi_x, dpi_y)?;
        page.icc_profile = profile;
        page
    } else {
        // tiff 0.11.3 computes tiled bottom-row padding from the global chunk
        // index instead of the per-plane index (image-rs/image-tiff#403), which
        // panics in `expand_chunk` on planes 1+ when `height % TileLength != 0`.
        if is_planar {
            if let Some(tile_length) = decoder.find_tag_unsigned::<u32>(Tag::TileLength)? {
                if tile_length == 0 || height % tile_length != 0 {
                    return Err(
                        "Planar tiled TIFF frames with partial bottom tiles are not supported by tiff 0.11.3"
                            .into(),
                    );
                }
            }
        }
        let source_channels = tiff_pdf_source_channels(color_type)?;
        decoder = configure_tiff_frame_limits(decoder, width, height, source_channels, is_planar)?;
        let mut decoded = DecodingResult::U8(Vec::new());
        // SAFETY(bounds): dimensions, pixel limit, sample type, planar tile edge case,
        // PipelineBudget reservation, and `configure_tiff_frame_limits` are all enforced above.
        #[allow(clippy::disallowed_methods)]
        let layout = decoder.read_image_to_buffer(&mut decoded)?;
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
        )?
    };
    Ok((page, decoder))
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
    dpi: (u32, u32),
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
    (dpi_x, dpi_y): (u32, u32),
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
        TiffColorType::CMYK(_) => 4,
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

/// Horizontal and vertical DPI of the frame as displayed; an axis without a
/// resolution that rounds to at least 1 DPI takes the other axis's value.
fn tiff_resolution_axes<R: Read + Seek>(decoder: &mut Decoder<R>) -> Option<(f64, f64)> {
    let mut resolution = |tag| {
        decoder
            .find_tag(tag)
            .ok()
            .flatten()
            .and_then(tiff_resolution_value_to_f64)
            .filter(|resolution| *resolution > 0.0)
    };
    let (x_resolution, y_resolution) =
        match (resolution(Tag::XResolution), resolution(Tag::YResolution)) {
            (Some(x), Some(y)) => (x, y),
            (Some(both), None) | (None, Some(both)) => (both, both),
            (None, None) => return None,
        };

    let scale = match decoder
        .find_tag_unsigned::<u16>(Tag::ResolutionUnit)
        .ok()
        .flatten()
        .unwrap_or(2)
    {
        2 => 1.0,
        3 => CM_PER_INCH,
        _ => return None,
    };
    Some((x_resolution * scale, y_resolution * scale))
}
fn read_tiff_dpi_axes<R: Read + Seek>(decoder: &mut Decoder<R>) -> Option<(u32, u32)> {
    let orientation = read_tiff_orientation(decoder);
    let (x, y) = tiff_resolution_axes(decoder)?;
    match (x.round() as u32, y.round() as u32) {
        (0, 0) => None,
        (0, dpi) | (dpi, 0) => Some((dpi, dpi)),
        (dx, dy) if swaps_tiff_axes(orientation) => Some((dy, dx)),
        axes => Some(axes),
    }
}
fn read_tiff_raw_dpi_axes<R: Read + Seek>(decoder: &mut Decoder<R>) -> Option<(f64, f64)> {
    let (x, y) = tiff_resolution_axes(decoder)?;
    // Positive finite and same existing sub-one rounded-axis fallback.
    let valid = |d: f64| d.is_finite() && d.round() >= 1. && d <= f64::from(u32::MAX);
    match (valid(x), valid(y)) {
        (true, true) => Some((x, y)),
        (true, false) => Some((x, x)),
        (false, true) => Some((y, y)),
        _ => None,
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
/// 64KiB encoded data plus ample room for the fixed-chunk spool descriptors.
pub(crate) const TINY_TIFF_RAM_SPOOL_BUDGET: u64 = 65 * 1024;
pub(crate) struct TiffFrameDescriptor {
    pub index: usize,
    pub estimated_peak_bytes: u64,
    pub streamed: bool,
    pub raw_spill_bytes: u64,
    pub tiny_ram_spill: bool,
}
struct TiffStreamPlan {
    width: u32,
    height: u32,
    bits: u8,
    channels: u8,
    color_type: TiffColorType,
    rows_per_strip: u32,
    chunk_width: u32,
    across: u32,
    strips: bool,
    big_endian: bool,
    planar: bool,
    chunks_per_plane: u32,
    alpha: bool,
    associated: bool,
    compression: u16,
    photometric: u16,
    fill_order: u16,
    predictor: u16,
    two_dimensional: bool,
    offsets: Vec<u64>,
    counts: Vec<u64>,
    estimated_peak_bytes: u64,
    compare_bilevel: bool,
    compact_gray8: bool,
    prefer_flate: bool,
}

const MAX_COMPACT_GRAY8_BYTES: u64 = 64 * 1024;

/// The bit order of the stored bytes; JPEG has only one, whatever the tag says.
fn tiff_fill_order<R: Read + Seek>(decoder: &mut Decoder<R>, compression: u16) -> Result<u16> {
    if compression == 7 {
        return Ok(1);
    }
    Ok(decoder
        .find_tag_unsigned::<u16>(Tag::FillOrder)?
        .unwrap_or(1))
}

fn tiff_stream_plan<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    limit: u64,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<Option<TiffStreamPlan>> {
    let (width, height) = decoder.dimensions()?;
    let color_type = match decoder.colortype()? {
        TiffColorType::Multiband {
            bit_depth: 8,
            num_samples: 2,
        } => resolve_tiff_pdf_color_type(decoder)?,
        other => other,
    };
    let (bits, channels) = match color_type {
        TiffColorType::Gray(bits @ (1 | 2 | 4 | 8 | 16)) => (bits, 1u8),
        TiffColorType::RGB(bits @ (8 | 16)) => (bits, 3u8),
        TiffColorType::CMYK(bits @ (8 | 16)) => (bits, 4u8),
        TiffColorType::GrayA(8) => (8, 2u8),
        TiffColorType::RGBA(8) => (8, 4u8),
        _ => return Ok(None),
    };
    // tiff colortype may intentionally omit ExtraSamples=0 (unspecified auxiliary)
    // from its color channels; raw strip storage still contains that sample.
    // Preserve the existing decoder-owned removal, not a false strip-size error.
    if decoder
        .find_tag_unsigned::<u16>(Tag::SamplesPerPixel)?
        .unwrap_or(1)
        != u16::from(channels)
    {
        return Ok(None);
    }
    if width == 0 || height == 0 {
        return Err("Invalid TIFF frame dimensions".into());
    }
    if bits == 1 {
        // Same limit as the reader, including packed row padding.
        let packed = u64::from(width)
            .div_ceil(8)
            .saturating_mul(u64::from(height));
        let oriented_packed = if swaps_tiff_axes(read_tiff_orientation(decoder)) {
            u64::from(height)
                .div_ceil(8)
                .saturating_mul(u64::from(width))
        } else {
            packed
        };
        if u64::from(width).saturating_mul(u64::from(height)) > crate::DEFAULT_MAX_BILEVEL_PIXELS
            || packed.max(oriented_packed) > 64 * 1024 * 1024
        {
            return Err(crate::too_large_error(format!(
                "Bilevel TIFF frame {width}x{height} exceeds the reader's pixel/packed-byte limit"
            )));
        }
    }
    let planar = is_tiff_planar(decoder);
    let alpha = matches!(color_type, TiffColorType::GrayA(8) | TiffColorType::RGBA(8));
    let associated = alpha && read_tiff_associated_alpha(decoder)?;
    let strips = decoder.get_chunk_type() == ChunkType::Strip;
    ensure_unsigned_tiff_samples(decoder, "streamed PDF TIFF")?;
    let compression = decoder
        .find_tag_unsigned::<u16>(Tag::Compression)?
        .unwrap_or(1);
    let photometric = decoder
        .find_tag_unsigned::<u16>(Tag::PhotometricInterpretation)?
        .unwrap_or(1);
    let fill_order = tiff_fill_order(decoder, compression)?;
    let predictor = decoder
        .find_tag_unsigned::<u16>(Tag::Predictor)?
        .unwrap_or(1);
    if !(match color_type {
        TiffColorType::Gray(_) => matches!(photometric, 0 | 1),
        TiffColorType::GrayA(8) => photometric == 1,
        TiffColorType::RGB(_) | TiffColorType::RGBA(8) => photometric == 2,
        TiffColorType::CMYK(_) => photometric == 5,
        _ => false,
    }) || !matches!(fill_order, 1 | 2)
        || !matches!(predictor, 1 | 2)
        || !matches!(compression, 1 | 2 | 3 | 4 | 5 | 7 | 8 | 32773 | 32946)
        || (matches!(compression, 2..=4)
            && (bits != 1 || predictor != 1 || (!strips && compression != 4)))
        || (predictor == 2 && (!matches!(compression, 5 | 8 | 32946) || !matches!(bits, 8 | 16)))
    {
        return Ok(None);
    }
    if matches!(color_type, TiffColorType::CMYK(_))
        && (decoder
            .find_tag_unsigned::<u16>(Tag::Unknown(332))?
            .unwrap_or(1)
            != 1
            || decoder
                .find_tag_unsigned::<u16>(Tag::Unknown(334))?
                .unwrap_or(4)
                != 4)
    {
        return Ok(None);
    }
    let (chunk_width, rows_per_strip) = if strips {
        (
            width,
            decoder
                .find_tag_unsigned::<u32>(Tag::RowsPerStrip)?
                .unwrap_or(height)
                .min(height),
        )
    } else {
        decoder.chunk_dimensions()
    };
    if chunk_width == 0 || rows_per_strip == 0 {
        return Err("TIFF chunk dimensions are zero".into());
    }
    if planar
        && !strips
        && height % rows_per_strip != 0
        && !matches!(compression, 1 | 5 | 8 | 32773 | 32946)
    {
        return Ok(None);
    }
    let across = width.div_ceil(chunk_width);
    if across > 1 && (u64::from(chunk_width) * u64::from(bits) * u64::from(channels)) % 8 != 0 {
        return Ok(None);
    }
    let chunks_per_plane = height
        .div_ceil(rows_per_strip)
        .checked_mul(across)
        .ok_or("TIFF chunk count overflow")?;
    let chunks = chunks_per_plane
        .checked_mul(if planar { u32::from(channels) } else { 1 })
        .ok_or("TIFF plane chunk count overflow")?;
    // The decoder already validated the header. Do not return to byte zero
    // for every IFD: that evicts the bounded window around the current frame.
    let big_endian = decoder.byte_order() == tiff::tags::ByteOrder::BigEndian;
    let metadata = u64::from(chunks)
        .saturating_mul(64)
        .saturating_add(tiff_profile_len(decoder))
        .saturating_add(2 * 1024 * 1024);
    if metadata > limit {
        return Ok(None);
    }
    let offsets = decoder.get_tag_u64_vec(if strips {
        Tag::StripOffsets
    } else {
        Tag::TileOffsets
    })?;
    let counts = decoder.get_tag_u64_vec(if strips {
        Tag::StripByteCounts
    } else {
        Tag::TileByteCounts
    })?;
    if offsets.len() != chunks as usize || counts.len() != offsets.len() {
        return Err("TIFF strip count does not match frame geometry".into());
    }
    let file_len = decoder.inner().seek(SeekFrom::End(0))?;
    for (&offset, &count) in offsets.iter().zip(&counts) {
        if count == 0 || offset.checked_add(count).is_none_or(|end| end > file_len) {
            return Err("TIFF strip lies outside input".into());
        }
    }
    let row_bytes = (u64::from(width) * u64::from(bits) * u64::from(channels)).div_ceil(8);
    let max_stored = counts.iter().copied().max().unwrap_or(0);
    // None, PackBits, Deflate and G4 use true row readers, not full strips.
    // G3/MH and LZW retain one admitted chunk pending future row decoder work.
    let mut peak = row_bytes.saturating_mul(8);
    if bits == 1 || (bits == 8 && channels == 1) {
        peak = peak.saturating_add(u64::from(width).saturating_mul(40));
    }
    if planar || !strips || matches!(compression, 2 | 3 | 7) {
        let decoded = (u64::from(chunk_width) * u64::from(bits) * u64::from(channels))
            .div_ceil(8)
            .saturating_mul(u64::from(rows_per_strip));
        if !strips {
            peak = peak.saturating_add(row_bytes.saturating_mul(u64::from(rows_per_strip)));
        }
        if decoded > Limits::default().decoding_buffer_size as u64
            || max_stored > Limits::default().intermediate_buffer_size as u64
        {
            return Ok(None);
        }
        peak = peak
            .saturating_add(decoded.saturating_mul(if compression == 7 { 12 } else { 2 }))
            .saturating_add(max_stored.saturating_mul(if compression == 7 { 4 } else { 2 }));
    }
    let orientation = read_tiff_orientation(decoder);
    if orientation != 1 {
        let out_w = if swaps_tiff_axes(orientation) {
            height
        } else {
            width
        };
        let out_h = if swaps_tiff_axes(orientation) {
            width
        } else {
            height
        };
        let out_stride = (u64::from(out_w) * u64::from(bits) * u64::from(channels)).div_ceil(8);
        let band = if swaps_tiff_axes(orientation) {
            out_stride.max(
                out_stride
                    .saturating_mul(u64::from(out_h))
                    .min(8 * 1024 * 1024),
            )
        } else {
            out_stride
        };
        peak = peak
            .saturating_add(band)
            .saturating_add(row_bytes.saturating_mul(2))
            .saturating_add(u64::from(out_w).saturating_mul(40))
            .saturating_add(out_stride.saturating_mul(3));
    }
    let (ow, oh) = if swaps_tiff_axes(orientation) {
        (height, width)
    } else {
        (width, height)
    };
    let packed = u64::from(ow).div_ceil(8).saturating_mul(u64::from(oh));
    let direct_compatible = orientation == 1
        && !alpha
        && !planar
        && strips
        && offsets.len() == 1
        && ((matches!(compression, 8 | 32946)
            && fill_order == 1
            && predictor == 1
            && (bits < 16 || big_endian))
            || (compression == 4 && fill_order == 1 && photometric == 0));
    // Trial depth reduction for a large Gray8 page costs a second full decode
    // even if every sample is exactly representable. Keep source depth; only
    // compact a small, explicitly admitted raw page that can be decoded once.
    let raw_gray8_bytes = u64::from(width).saturating_mul(u64::from(height));
    let compact_gray8 = color_type == TiffColorType::Gray(8)
        && orientation == 1
        && !direct_compatible
        && tiff_profile_len(decoder) == 0
        && raw_gray8_bytes <= MAX_COMPACT_GRAY8_BYTES
        && metadata
            .saturating_add(peak)
            .saturating_add(raw_gray8_bytes)
            <= limit;
    if compact_gray8 {
        peak = peak.saturating_add(raw_gray8_bytes);
    }
    let estimated_peak_bytes = metadata.saturating_add(peak);
    if estimated_peak_bytes > limit {
        return Ok(None);
    }
    let two_dimensional = decoder
        .find_tag_unsigned::<u32>(Tag::Unknown(T4_OPTIONS_TAG))?
        .unwrap_or(0)
        & 1
        != 0;
    let mut plan = TiffStreamPlan {
        width,
        height,
        bits,
        channels,
        color_type,
        rows_per_strip,
        chunk_width,
        across,
        strips,
        big_endian,
        planar,
        chunks_per_plane,
        alpha,
        associated,
        compression,
        photometric,
        fill_order,
        predictor,
        two_dimensional,
        offsets,
        counts,
        estimated_peak_bytes,
        compare_bilevel: false,
        compact_gray8,
        prefer_flate: false,
    };
    // A few independently decodable full G4 strips can reveal a strong
    // packed-Flate advantage. Never use the sample to infer page pixels.
    let sample_peak = estimated_peak_bytes.saturating_add(FLATE_ENCODER_FIXED_OVERHEAD_BYTES);
    if color_type == TiffColorType::Gray(1)
        && compression == 4
        && orientation == 1
        && !planar
        && strips
        && !direct_compatible
        && u16::try_from(width).is_ok()
        && packed > 64 * 1024
        && packed <= 2 * 1024 * 1024
        && height / rows_per_strip >= 4
        && row_bytes.saturating_mul(u64::from(rows_per_strip)) <= 64 * 1024
        && sample_peak <= limit
    {
        plan.prefer_flate = sampled_tiff_g4_prefers_flate(decoder, &plan, &mut cancel)?;
        plan.estimated_peak_bytes = sample_peak;
    }
    // Weak samples retain the existing full compact comparator if admitted.
    // Sample and trial allocations are sequential, not simultaneous.
    let trial_peak = estimated_peak_bytes
        .saturating_add(estimate_bilevel_encode_peak_bytes(ow, oh).saturating_mul(2));
    plan.compare_bilevel = (color_type == TiffColorType::Gray(1) || compact_gray8)
        && !plan.prefer_flate
        && !direct_compatible
        && packed <= 2 * 1024 * 1024
        && trial_peak <= limit;
    if plan.compare_bilevel {
        plan.estimated_peak_bytes = plan.estimated_peak_bytes.max(trial_peak);
    }
    Ok(Some(plan))
}

/// Restrict the optimization to exactly bounded unrotated Gray8 strip streams.
/// The full-depth filtered input is an upper bound for 2/4-bit Flate output;
/// a 1-bit trial retains at most the fallback Flate bytes. Direct Deflate may
/// be larger than recompression, so include its known stored length.
fn tiny_ram_spill(plan: &TiffStreamPlan, orientation: u16) -> bool {
    if orientation != 1
        || plan.alpha
        || plan.planar
        || !plan.strips
        || plan.color_type != TiffColorType::Gray(8)
        || plan.compression == 7
    {
        return false;
    }
    let direct = plan.offsets.len() == 1
        && matches!(plan.compression, 8 | 32946)
        && plan.fill_order == 1
        && plan.predictor == 1;
    // Other bilevel streaming G4 can have a larger encoded bound.
    if !direct && !plan.compare_bilevel {
        return false;
    }
    let input = (u64::from(plan.width) + 1).saturating_mul(u64::from(plan.height));
    let mut bound = input.saturating_add(flate_worst_case_overhead(input));
    if direct {
        bound = bound.max(plan.counts[0]);
    }
    bound <= 64 * 1024
}

/// Why a frame that no exact path took would come out wrong, in words for the person who chose it.
fn refused_tiff_layout<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    compression: u16,
) -> Result<Option<&'static str>> {
    let tiled = decoder.get_chunk_type() == ChunkType::Tile;
    if !matches!(compression, 2..=4) && tiff_fill_order(decoder, compression)? != 1 {
        return Ok(Some(if tiled {
            "the bits of its tiles are stored in reverse order"
        } else if is_tiff_planar(decoder) {
            "its colors are stored separately with the bits in reverse order"
        } else {
            "its bits are stored in reverse order in a way that is not supported"
        }));
    }
    if decoder.find_tag_unsigned::<u16>(Tag::PhotometricInterpretation)? != Some(6) {
        return Ok(None);
    }
    Ok(Some(if compression == 6 {
        "it uses the old form of JPEG compression"
    } else if compression != 7 {
        "its colors are stored as brightness and color difference (YCbCr) without JPEG compression"
    } else if is_tiff_planar(decoder) {
        "its JPEG colors are stored separately"
    } else if decoder
        .find_tag_unsigned::<u16>(Tag::Unknown(531))?
        .unwrap_or(1)
        != 1
    {
        "its JPEG colors do not sit in the middle between the pixels (cosited YCbCr)"
    } else {
        "its JPEG colors use a layout that is not supported, or need too much memory"
    }))
}

pub(crate) fn legacy_tiff_frame_peak_bytes<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    max_pixels: u64,
    source_label: &str,
) -> Result<u64> {
    let (width, height) = decoder.dimensions()?;
    let compression = decoder
        .find_tag_unsigned::<u16>(Tag::Compression)?
        .unwrap_or(1);
    if let Some(reason) = refused_tiff_layout(decoder, compression)? {
        return Err(format!("{source_label}: this TIFF cannot be read, because {reason}").into());
    }
    let color = resolve_tiff_pdf_color_type(decoder)?;
    if matches!(color, TiffColorType::GrayA(8) | TiffColorType::RGBA(8)) {
        return Err(crate::too_large_error(format!(
            "{source_label}: this TIFF cannot be read, because its transparency is stored in a way that is not supported, or needs too much memory"
        )));
    }
    assert_pixel_limit(width, height, frame_pixel_limit(color, max_pixels))
        .map_err(|err| crate::too_large_error(format!("{source_label}: {err}")))?;
    let orientation = read_tiff_orientation(decoder);
    let planar = is_tiff_planar(decoder);
    let peak =
        estimate_tiff_pdf_frame_peak_bytes_for_layout(width, height, color, orientation, planar);
    Ok(peak.saturating_add(tiff_profile_len(decoder)))
}

pub(crate) fn probe_tiff_frames<R: Read + Seek>(
    mut reader: R,
    source_label: &str,
    max_pixels: u64,
    max_frames: usize,
    limit: u64,
    mut on_frame: impl FnMut(usize),
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<Vec<TiffFrameDescriptor>> {
    cancel()?;
    on_frame(0);
    cancel()?;
    let (header, input, first_peak) = checked_tiff_input(&mut reader, limit)?;
    let mut directory_peak = first_peak;
    let mut decoder = match Decoder::new(input) {
        Ok(decoder) => decoder.with_limits(job_tiff_limits(limit)),
        Err(error) => {
            verify_tiff_ifd_chain_progress(
                &mut reader,
                source_label,
                max_frames,
                true,
                &mut on_frame,
                &mut cancel,
            )?;
            on_frame(0);
            return Err(error.into());
        }
    };
    let mut frames = Vec::new();
    loop {
        cancel()?;
        if frames.len() >= max_frames {
            return Err(
                format!("TIFF frame count is capped at {max_frames}: {source_label}").into(),
            );
        }
        let photo = decoder
            .find_tag_unsigned::<u16>(Tag::PhotometricInterpretation)?
            .unwrap_or(1);
        let jpeg = if matches!(photo, 1 | 6)
            && decoder.find_tag_unsigned::<u16>(Tag::Compression)? == Some(7)
        {
            jpeg_tiff_stream_plan(&mut decoder, limit)?
        } else {
            None
        };
        let (estimated_peak_bytes, streamed, raw_spill_bytes, tiny_ram_spill) = if photo == 3 {
            let plan = palette_stream_plan(&mut decoder, limit)?;
            (plan.estimated_peak_bytes, true, plan.raw_spill_bytes, false)
        } else if let Some(plan) = jpeg {
            (plan.estimated_peak_bytes, true, plan.raw_spill_bytes, false)
        } else if let Some(plan) = tiff_stream_plan(&mut decoder, limit, &mut cancel)? {
            let orientation = read_tiff_orientation(&mut decoder);
            let raw = if orientation != 1 {
                (u64::from(plan.width) * u64::from(plan.bits) * u64::from(plan.channels))
                    .div_ceil(8)
                    .saturating_mul(u64::from(plan.height))
            } else {
                0
            };
            let tiny = tiny_ram_spill(&plan, orientation);
            let peak = plan.estimated_peak_bytes.saturating_add(if tiny {
                TINY_TIFF_RAM_SPOOL_BUDGET
            } else {
                0
            });
            (peak, true, raw, tiny)
        } else {
            (
                legacy_tiff_frame_peak_bytes(&mut decoder, max_pixels, source_label)?,
                false,
                0,
                false,
            )
        };
        // A fresh worker opens the first directory even when its assigned
        // page is later. Include both reads in that page's reservation.
        frames.push(TiffFrameDescriptor {
            index: frames.len(),
            estimated_peak_bytes: estimated_peak_bytes.max(first_peak).max(directory_peak),
            streamed,
            raw_spill_bytes,
            tiny_ram_spill,
        });
        let Some(pointer) = decoder.image_ifd().directory().next() else {
            break;
        };
        let next = frames.len();
        on_frame(next);
        cancel()?;
        if next >= max_frames {
            return Err(
                format!("TIFF frame count is capped at {max_frames}: {source_label}").into(),
            );
        }
        directory_peak = header.check_tags(decoder.inner(), pointer.0, limit)?;
        if let Err(error) = decoder.next_image() {
            drop(decoder);
            verify_tiff_ifd_chain_progress(
                &mut reader,
                source_label,
                max_frames,
                true,
                &mut on_frame,
                &mut cancel,
            )?;
            on_frame(next);
            return Err(error.into());
        }
    }
    Ok(frames)
}

/// The stored bytes of one strip or tile. FillOrder 2 keeps the bits of every byte in reverse, and
/// they turn back before any decompression, as in libtiff.
///
/// The row readers below ask a strip for exactly its rows. Writers pad strips, store a last strip at
/// full RowsPerStrip height and leave out end codes; what follows the last row is not picture. A strip
/// that ends before its last row is damaged.
struct StoredChunk<R> {
    input: std::io::Take<R>,
    reversed: Option<Vec<u8>>,
    at: usize,
}
impl<R: BufRead + Seek> StoredChunk<R> {
    fn open(mut reader: R, offset: u64, count: u64, fill_order: u16) -> std::io::Result<Self> {
        reader.seek(SeekFrom::Start(offset))?;
        Ok(Self {
            input: reader.take(count),
            reversed: (fill_order == 2).then(Vec::new),
            at: 0,
        })
    }
}
impl<R: BufRead> StoredChunk<R> {
    fn left(&self) -> u64 {
        let held = self
            .reversed
            .as_ref()
            .map_or(0, |held| held.len() - self.at);
        self.input.limit() + held as u64
    }
}
impl<R: BufRead> BufRead for StoredChunk<R> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        let Some(held) = &mut self.reversed else {
            return self.input.fill_buf();
        };
        if self.at == held.len() {
            let stored = self.input.fill_buf()?;
            held.clear();
            held.extend(stored.iter().map(|byte| byte.reverse_bits()));
            let len = held.len();
            self.input.consume(len);
            self.at = 0;
        }
        Ok(&held[self.at..])
    }
    fn consume(&mut self, amount: usize) {
        if self.reversed.is_some() {
            self.at += amount;
        } else {
            self.input.consume(amount);
        }
    }
}
impl<R: BufRead> Read for StoredChunk<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let available = self.fill_buf()?;
        let len = available.len().min(out.len());
        out[..len].copy_from_slice(&available[..len]);
        self.consume(len);
        Ok(len)
    }
}

fn raw_tiff_rows<R: Read>(
    mut input: R,
    row: &mut [u8],
    rows: u32,
    mut emit: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<()> {
    for _ in 0..rows {
        input.read_exact(row)?;
        emit(row)?;
    }
    Ok(())
}

/// Whether the stored bytes are one zlib stream of exactly these rows, which a PDF can take unchanged.
fn deflate_tiff_rows<R: BufRead>(
    mut input: StoredChunk<R>,
    row: &mut [u8],
    rows: u32,
    mut emit: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<bool> {
    use flate2::{Decompress, FlushDecompress, Status};
    let mut z = Decompress::new(true);
    let (mut y, mut used) = (0, 0usize);
    let mut extra = [0u8; 1];
    loop {
        let before_in = z.total_in();
        let before_out = z.total_out();
        let available = input.fill_buf()?;
        // Past the last row the stream is only asked for its end, which checks its sum.
        let dst = if y < rows {
            &mut row[used..]
        } else {
            &mut extra[..]
        };
        let status = z.decompress(available, dst, FlushDecompress::None)?;
        let consumed = (z.total_in() - before_in) as usize;
        let written = (z.total_out() - before_out) as usize;
        input.consume(consumed);
        if y == rows && written != 0 {
            return Ok(false);
        }
        used += written;
        if y < rows && used == row.len() {
            emit(row)?;
            y += 1;
            used = 0;
        }
        if status == Status::StreamEnd {
            return if y == rows {
                Ok(input.left() == 0)
            } else {
                Err("TIFF Deflate strip ends before its last row".into())
            };
        }
        if consumed == 0 && written == 0 {
            return if y == rows {
                Ok(false)
            } else {
                Err("TIFF Deflate strip is incomplete".into())
            };
        }
    }
}

fn lzw_tiff_rows<R: BufRead>(
    mut input: R,
    row: &mut [u8],
    rows: u32,
    mut emit: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<()> {
    let mut decoder = weezl::decode::Configuration::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
        .with_yield_on_full_buffer(true)
        .build();
    let (mut y, mut used) = (0, 0usize);
    let mut stagnant = 0;
    while y < rows {
        let available = input.fill_buf()?;
        let result = decoder.decode_bytes(available, &mut row[used..]);
        input.consume(result.consumed_in);
        used += result.consumed_out;
        if used == row.len() {
            emit(row)?;
            y += 1;
            used = 0;
        }
        match result
            .status
            .map_err(|e| format!("Invalid TIFF LZW stream: {e}"))?
        {
            weezl::LzwStatus::Done => {
                if y != rows {
                    return Err("TIFF LZW strip ends before its last row".into());
                }
            }
            weezl::LzwStatus::NoProgress | weezl::LzwStatus::Ok => {
                // weezl can emit buffered symbols without consuming more input.
                if result.consumed_in == 0 && result.consumed_out == 0 {
                    // A buffered CLEAR may have no observable byte counters.
                    // At most seven 9-bit codes fit in weezl's 64-bit buffer.
                    stagnant += 1;
                    if stagnant == 8 {
                        return Err("TIFF LZW strip is incomplete".into());
                    }
                } else {
                    stagnant = 0;
                }
            }
        }
    }
    Ok(())
}

/// PackBits runs may cross rows, so the open run outlives the row it started in.
fn packbits_tiff_rows<R: Read>(
    mut input: R,
    row: &mut [u8],
    rows: u32,
    mut emit: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<()> {
    let mut remaining = 0usize;
    let mut repeated = None;
    let mut token = [0u8; 1];
    for _ in 0..rows {
        let mut pos = 0;
        while pos < row.len() {
            if remaining == 0 {
                input.read_exact(&mut token)?;
                match token[0] {
                    0..=127 => {
                        remaining = usize::from(token[0]) + 1;
                        repeated = None;
                    }
                    128 => continue,
                    _ => {
                        remaining = 257 - usize::from(token[0]);
                        input.read_exact(&mut token)?;
                        repeated = Some(token[0]);
                    }
                }
            }
            let n = remaining.min(row.len() - pos);
            if let Some(value) = repeated {
                row[pos..pos + n].fill(value);
            } else {
                input.read_exact(&mut row[pos..pos + n])?;
            }
            pos += n;
            remaining -= n;
        }
        emit(row)?;
    }
    Ok(())
}

fn streamed_chunk_bytes<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    index: u32,
    bits: u8,
) -> Result<Vec<u8>> {
    match decoder.read_chunk(index)? {
        DecodingResult::U8(pixels) if bits <= 8 => Ok(pixels),
        DecodingResult::U16(samples) if bits == 16 => {
            let mut pixels = Vec::with_capacity(
                samples
                    .len()
                    .checked_mul(2)
                    .ok_or("TIFF sample size overflow")?,
            );
            for sample in samples {
                pixels.extend_from_slice(&sample.to_be_bytes());
            }
            Ok(pixels)
        }
        _ => Err("Decoded TIFF chunk has unexpected sample type".into()),
    }
}

fn streamed_plane<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    chunk: u32,
    w: u32,
    h: u32,
) -> Result<Vec<u8>> {
    let bytes = usize::from(plan.bits / 8);
    let stride = (plan.chunk_width as usize)
        .checked_mul(bytes)
        .ok_or("TIFF tile plane row overflow")?;
    let visible = (w as usize)
        .checked_mul(bytes)
        .ok_or("TIFF tile plane row overflow")?;
    let mut row = vec![0u8; stride];
    let mut result = Vec::with_capacity(
        visible
            .checked_mul(h as usize)
            .ok_or("TIFF tile plane size overflow")?,
    );
    let rows = if plan.strips { h } else { plan.rows_per_strip };
    let mut y = 0u32;
    let consume = |row: &mut [u8]| -> Result<()> {
        // Numeric predictor operates on a single plane, not interleaved RGB/A.
        if plan.bits == 16 {
            for i in (0..row.len()).step_by(2) {
                let pair = [row[i], row[i + 1]];
                let mut v = if plan.big_endian {
                    u16::from_be_bytes(pair)
                } else {
                    u16::from_le_bytes(pair)
                };
                if plan.predictor == 2 && i >= 2 {
                    v = v.wrapping_add(u16::from_be_bytes([row[i - 2], row[i - 1]]));
                }
                row[i..i + 2].copy_from_slice(&v.to_be_bytes());
            }
        } else if plan.predictor == 2 {
            for i in 1..row.len() {
                row[i] = row[i].wrapping_add(row[i - 1]);
            }
        }
        if y < h {
            result.extend_from_slice(&row[..visible]);
        }
        y += 1;
        Ok(())
    };
    let input = StoredChunk::open(
        decoder.inner(),
        plan.offsets[chunk as usize],
        plan.counts[chunk as usize],
        plan.fill_order,
    )?;
    match plan.compression {
        1 => raw_tiff_rows(input, &mut row, rows, consume)?,
        5 => lzw_tiff_rows(input, &mut row, rows, consume)?,
        32773 => packbits_tiff_rows(input, &mut row, rows, consume)?,
        8 | 32946 => {
            deflate_tiff_rows(input, &mut row, rows, consume)?;
        }
        _ => return Err("Unsupported TIFF plane compression".into()),
    }
    Ok(result)
}

/// The visible part of one tile, read a whole tile row at a time. The TIFF library reads the rows of
/// edge tiles in pieces, and then refuses sound LZW tiles whose rows are only a few bytes wide.
fn streamed_tile<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    index: u32,
    visible: usize,
    rows: u32,
) -> Result<Vec<u8>> {
    let stride = usize::try_from(
        (u64::from(plan.chunk_width) * u64::from(plan.bits) * u64::from(plan.channels)).div_ceil(8),
    )?;
    let mut row = vec![0u8; stride];
    let mut pixels = Vec::with_capacity(
        visible
            .checked_mul(rows as usize)
            .ok_or("TIFF tile size overflow")?,
    );
    let consume = |row: &mut [u8]| -> Result<()> {
        normalize_tiff_raw_row(plan, row);
        pixels.extend_from_slice(&row[..visible]);
        Ok(())
    };
    let input = StoredChunk::open(
        decoder.inner(),
        plan.offsets[index as usize],
        plan.counts[index as usize],
        plan.fill_order,
    )?;
    match plan.compression {
        1 => raw_tiff_rows(input, &mut row, rows, consume)?,
        5 => lzw_tiff_rows(input, &mut row, rows, consume)?,
        32773 => packbits_tiff_rows(input, &mut row, rows, consume)?,
        8 | 32946 => {
            deflate_tiff_rows(input, &mut row, rows, consume)?;
        }
        _ => return Err("Unsupported TIFF tile compression".into()),
    }
    Ok(pixels)
}

fn streamed_g4_tile<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    index: u32,
    w: u32,
    h: u32,
) -> Result<Vec<u8>> {
    let stride = (w as usize).div_ceil(8);
    let mut pixels = Vec::with_capacity(
        stride
            .checked_mul(h as usize)
            .ok_or("TIFF G4 tile size overflow")?,
    );
    let mut y = 0;
    let reader = decoder.inner();
    reader.seek(SeekFrom::Start(plan.offsets[index as usize]))?;
    let bytes = reader.take(plan.counts[index as usize]).bytes().map(|v| {
        v.map(|b| {
            if plan.fill_order == 2 {
                b.reverse_bits()
            } else {
                b
            }
        })
    });
    decode_g4_rows_stream(bytes, plan.chunk_width, plan.rows_per_strip, |row| {
        if plan.photometric == 0 {
            row.iter_mut().for_each(|b| *b = !*b);
        }
        if y < h {
            pixels.extend_from_slice(&row[..stride]);
        }
        y += 1;
        Ok(())
    })?;
    Ok(pixels)
}

fn streamed_planar_or_chunk_bytes<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    index: u32,
    expected: usize,
) -> Result<Vec<u8>> {
    if !plan.planar || plan.channels == 1 {
        return streamed_chunk_bytes(decoder, index, plan.bits);
    }
    let bytes_per_sample = usize::from(plan.bits / 8);
    let channels = usize::from(plan.channels);
    let bytes_per_pixel = channels * bytes_per_sample;
    let mut interleaved = vec![0u8; expected];
    for channel in 0..channels {
        let chunk = index + channel as u32 * plan.chunks_per_plane;
        let partial = !plan.height.is_multiple_of(plan.rows_per_strip);
        // The library ignores FillOrder. Our row readers restore it before decompression.
        let plane = if plan.fill_order == 2 || (!plan.strips && (partial || plan.compression == 5))
        {
            let x = (index % plan.across) * plan.chunk_width;
            let y = (index / plan.across) * plan.rows_per_strip;
            streamed_plane(
                decoder,
                plan,
                chunk,
                plan.chunk_width.min(plan.width - x),
                plan.rows_per_strip.min(plan.height - y),
            )?
        } else {
            streamed_chunk_bytes(decoder, chunk, plan.bits)?
        };
        if plane.len() != expected / channels {
            return Err("Decoded TIFF plane has unexpected size".into());
        }
        for (pixel, sample) in interleaved
            .chunks_exact_mut(bytes_per_pixel)
            .zip(plane.chunks_exact(bytes_per_sample))
        {
            let start = channel * bytes_per_sample;
            pixel[start..start + bytes_per_sample].copy_from_slice(sample);
        }
    }
    Ok(interleaved)
}

fn normalize_tiff_raw_row(plan: &TiffStreamPlan, row: &mut [u8]) {
    let channels = usize::from(plan.channels);
    if plan.bits == 16 {
        // Work in numeric sample order for Predictor 2, then write PDF BE16.
        for index in 0..row.len() / 2 {
            let i = index * 2;
            let bytes = [row[i], row[i + 1]];
            let mut sample = if plan.big_endian {
                u16::from_be_bytes(bytes)
            } else {
                u16::from_le_bytes(bytes)
            };
            if plan.predictor == 2 && index >= channels {
                let j = (index - channels) * 2;
                sample = sample.wrapping_add(u16::from_be_bytes([row[j], row[j + 1]]));
            }
            row[i..i + 2].copy_from_slice(&sample.to_be_bytes());
        }
    } else if plan.predictor == 2 {
        for i in channels..row.len() {
            row[i] = row[i].wrapping_add(row[i - channels]);
        }
    }
    if plan.photometric == 0 {
        row.iter_mut().for_each(|v| *v = !*v);
    }
}

fn stream_tiff_tile_rows<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    stride: usize,
    mut cancel: impl FnMut() -> Result<()>,
    mut emit: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<()> {
    let bpp = u64::from(plan.bits) * u64::from(plan.channels);
    for band in 0..plan.height.div_ceil(plan.rows_per_strip) {
        let y = band * plan.rows_per_strip;
        let h = plan.rows_per_strip.min(plan.height - y);
        let mut rows = vec![
            0u8;
            stride
                .checked_mul(h as usize)
                .ok_or("TIFF tile row band overflow")?
        ];
        for col in 0..plan.across {
            cancel()?;
            let x = col * plan.chunk_width;
            let w = plan.chunk_width.min(plan.width - x);
            let tile_stride = usize::try_from((u64::from(w) * bpp).div_ceil(8))?;
            let start = usize::try_from(u64::from(x) * bpp / 8)?;
            let index = band * plan.across + col;
            let pixels = if plan.compression == 4 {
                streamed_g4_tile(decoder, plan, index, w, h)?
            } else if (!plan.planar || plan.channels == 1)
                && matches!(plan.compression, 1 | 5 | 8 | 32773 | 32946)
            {
                streamed_tile(decoder, plan, index, tile_stride, h)?
            } else {
                streamed_planar_or_chunk_bytes(
                    decoder,
                    plan,
                    index,
                    tile_stride
                        .checked_mul(h as usize)
                        .ok_or("TIFF tile size overflow")?,
                )?
            };
            if pixels.len()
                != tile_stride
                    .checked_mul(h as usize)
                    .ok_or("TIFF tile size overflow")?
                || start
                    .checked_add(tile_stride)
                    .is_none_or(|end| end > stride)
            {
                return Err("Decoded TIFF tile has unexpected size".into());
            }
            for (dst, src) in rows
                .chunks_exact_mut(stride)
                .zip(pixels.chunks_exact(tile_stride))
            {
                dst[start..start + tile_stride].copy_from_slice(src);
            }
        }
        for row in rows.chunks_exact_mut(stride) {
            emit(row)?;
        }
    }
    Ok(())
}

fn stream_tiff_g4_strip<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    offset: u64,
    count: u64,
    rows: u32,
    mut emit: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<()> {
    let r = decoder.inner();
    r.seek(SeekFrom::Start(offset))?;
    let bytes = r.take(count).bytes().map(|v| {
        v.map(|b| {
            if plan.fill_order == 2 {
                b.reverse_bits()
            } else {
                b
            }
        })
    });
    decode_g4_rows_stream(bytes, plan.width, rows, |row| {
        if plan.photometric == 0 {
            row.iter_mut().for_each(|v| *v = !*v);
        }
        emit(row)
    })?;
    Ok(())
}

fn sampled_tiff_g4_prefers_flate<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<bool> {
    let full = (plan.height / plan.rows_per_strip) as usize;
    for index in [full / 4, full / 2, full - full.div_ceil(4)] {
        cancel()?;
        let mut z =
            flate2::write::ZlibEncoder::new(std::io::sink(), flate2::Compression::default());
        let mut rows_done = 0u32;
        stream_tiff_g4_strip(
            decoder,
            plan,
            plan.offsets[index],
            plan.counts[index],
            plan.rows_per_strip,
            |row| {
                rows_done += 1;
                if rows_done.is_multiple_of(256) {
                    cancel()?;
                }
                z.write_all(row)?;
                Ok(())
            },
        )?;
        z.try_finish()?;
        // Strong savings on each sample compensate for separate source
        // reference-line resets versus the continuous output G4 alternative.
        if z.total_out() > plan.counts[index] / 2 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The callback receives native-format grayscale bytes normalized to
/// BlackIsZero. For one bit, zero is black; PDF G4 encoder is fed the inverted
/// canonical black-is-one rows separately. Answers whether every strip was one Deflate stream of
/// exactly its rows.
fn stream_tiff_rows<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    mut cancel: impl FnMut() -> Result<()>,
    mut emit: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<bool> {
    let stride = usize::try_from(
        (u64::from(plan.width) * u64::from(plan.bits) * u64::from(plan.channels)).div_ceil(8),
    )?;
    if !plan.strips {
        stream_tiff_tile_rows(decoder, plan, stride, cancel, emit)?;
        return Ok(false);
    }
    let mut exact = !plan.planar && matches!(plan.compression, 8 | 32946);
    let mut row = vec![0u8; stride];
    let mut emitted_rows = 0u32;
    for (index, (&offset, &count)) in plan
        .offsets
        .iter()
        .zip(&plan.counts)
        .take(plan.chunks_per_plane as usize)
        .enumerate()
    {
        cancel()?;
        let mut emit_checked = |row: &mut [u8]| -> Result<()> {
            emitted_rows += 1;
            if emitted_rows.is_multiple_of(256) {
                cancel()?;
            }
            emit(row)
        };
        let y = u32::try_from(index)?
            .checked_mul(plan.rows_per_strip)
            .ok_or("TIFF row position overflow")?;
        let rows = plan.rows_per_strip.min(plan.height - y);
        if plan.planar && plan.channels > 1 {
            let expected = stride
                .checked_mul(rows as usize)
                .ok_or("TIFF planar strip size overflow")?;
            let mut pixels = streamed_planar_or_chunk_bytes(decoder, plan, index as u32, expected)?;
            if pixels.len() != expected {
                return Err("Decoded TIFF planar strip size mismatch".into());
            }
            for row in pixels.chunks_exact_mut(stride) {
                emit_checked(row)?;
            }
            continue;
        }
        match plan.compression {
            1 | 5 | 8 | 32773 | 32946 => {
                let input = StoredChunk::open(decoder.inner(), offset, count, plan.fill_order)?;
                let normalized = |row: &mut [u8]| -> Result<()> {
                    normalize_tiff_raw_row(plan, row);
                    emit_checked(row)
                };
                match plan.compression {
                    1 => raw_tiff_rows(input, &mut row, rows, normalized)?,
                    5 => lzw_tiff_rows(input, &mut row, rows, normalized)?,
                    32773 => packbits_tiff_rows(input, &mut row, rows, normalized)?,
                    _ => exact &= deflate_tiff_rows(input, &mut row, rows, normalized)?,
                }
            }
            4 => stream_tiff_g4_strip(decoder, plan, offset, count, rows, emit_checked)?,
            2 | 3 => {
                let mut stored = vec![0; usize::try_from(count)?];
                let r = decoder.inner();
                r.seek(SeekFrom::Start(offset))?;
                r.read_exact(&mut stored)?;
                if plan.fill_order == 2 {
                    stored.iter_mut().for_each(|b| *b = b.reverse_bits());
                }
                let mut bitmap = vec![
                    0u8;
                    stride
                        .checked_mul(rows as usize)
                        .ok_or("TIFF strip size overflow")?
                ];
                if plan.compression == 2 {
                    decode_modified_huffman_rows(
                        stored.iter().copied().map(Ok),
                        plan.width,
                        stride,
                        &mut bitmap,
                    )?;
                } else {
                    decode_g3_rows(
                        stored.iter().copied().map(Ok),
                        plan.width,
                        plan.two_dimensional,
                        stride,
                        &mut bitmap,
                    )?;
                }
                for row in bitmap.chunks_exact_mut(stride) {
                    if plan.photometric == 0 {
                        row.iter_mut().for_each(|v| *v = !*v);
                    }
                    emit_checked(row)?;
                }
            }
            _ => {
                let mut pixels = streamed_chunk_bytes(decoder, index as u32, plan.bits)?;
                if pixels.len()
                    != stride
                        .checked_mul(rows as usize)
                        .ok_or("TIFF strip size overflow")?
                {
                    return Err("Decoded TIFF strip has unexpected size".into());
                }
                for row in pixels.chunks_exact_mut(stride) {
                    emit_checked(row)?;
                }
            }
        }
    }
    Ok(exact)
}

fn copy_whole_tiff_stream<R: BufRead + Seek, W: Write>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    sink: &mut W,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<()> {
    let reader = decoder.inner();
    reader.seek(SeekFrom::Start(plan.offsets[0]))?;
    let mut remaining = plan.counts[0];
    let mut buf = [0u8; 32 * 1024];
    while remaining != 0 {
        cancel()?;
        let n = remaining.min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..n])?;
        sink.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    Ok(())
}

fn write_tiff_alpha_or_color<R: BufRead + Seek, W: Write + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    sink: &mut W,
    alpha: bool,
    cancel: impl FnMut() -> Result<()>,
) -> Result<StreamData> {
    let channels = usize::from(plan.channels);
    let output_channels = if alpha { 1 } else { channels - 1 };
    let stride = (plan.width as usize)
        .checked_mul(output_channels)
        .ok_or("TIFF alpha row overflow")?;
    let offset = sink.stream_position()?;
    let mut selected = vec![0u8; stride];
    let mut previous = vec![0u8; stride];
    let mut filtered = vec![0u8; stride];
    let mut z = flate2::write::ZlibEncoder::new(&mut *sink, flate2::Compression::default());
    stream_tiff_rows(decoder, plan, cancel, |row| {
        for (dst, pixel) in selected
            .chunks_exact_mut(output_channels)
            .zip(row.chunks_exact(channels))
        {
            if alpha {
                dst[0] = pixel[channels - 1];
            } else {
                dst.copy_from_slice(&pixel[..channels - 1]);
            }
        }
        z.write_all(&[2])?;
        for ((dst, &sample), &prior) in filtered.iter_mut().zip(&selected).zip(&previous) {
            *dst = sample.wrapping_sub(prior);
        }
        z.write_all(&filtered)?;
        previous.copy_from_slice(&selected);
        Ok(())
    })?;
    z.finish()?;
    let len = sink
        .stream_position()?
        .checked_sub(offset)
        .ok_or("TIFF alpha stream position overflow")?;
    Ok(StreamData { offset, len })
}

fn exact_gray_depth(samples: &[u8]) -> u8 {
    let mut bits = 1;
    for &sample in samples {
        let needed = if matches!(sample, 0 | 255) {
            1
        } else if sample.is_multiple_of(85) {
            2
        } else if sample.is_multiple_of(17) {
            4
        } else {
            return 8;
        };
        bits = bits.max(needed);
    }
    bits
}

fn pack_exact_gray_row(row: &[u8], bits: u8, packed: &mut [u8]) {
    fn pack<const BITS: u8, const GROUP: usize>(row: &[u8], packed: &mut [u8]) {
        debug_assert_eq!(packed.len(), row.len().div_ceil(GROUP));
        for (dst, src) in packed.iter_mut().zip(row.chunks(GROUP)) {
            let mut byte = 0u8;
            for &sample in src {
                byte = (byte << BITS) | (sample >> (8 - BITS));
            }
            *dst = byte << ((GROUP - src.len()) * usize::from(BITS));
        }
    }
    match bits {
        1 => pack::<1, 8>(row, packed),
        2 => pack::<2, 4>(row, packed),
        4 => pack::<4, 2>(row, packed),
        _ => unreachable!("validated compact gray depth"),
    }
}

fn stream_tiff_output_rows<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &TiffStreamPlan,
    compact: Option<&mut [u8]>,
    mut cancel: impl FnMut() -> Result<()>,
    mut emit: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<()> {
    if let Some(pixels) = compact {
        for (index, row) in pixels.chunks_exact_mut(plan.width as usize).enumerate() {
            if index.is_multiple_of(256) {
                cancel()?;
            }
            emit(row)?;
        }
        Ok(())
    } else {
        stream_tiff_rows(decoder, plan, cancel, emit)?;
        Ok(())
    }
}

use std::cell::{Cell, RefCell};

fn copy_tiff_pixel(src: &[u8], sx: usize, dst: &mut [u8], dx: usize, bpp: usize) {
    if bpp.is_multiple_of(8) {
        let bytes = bpp / 8;
        dst[dx * bytes..(dx + 1) * bytes].copy_from_slice(&src[sx * bytes..(sx + 1) * bytes]);
    } else {
        let per_byte = 8 / bpp;
        let mask = ((1u16 << bpp) - 1) as u8;
        let shift_src = (per_byte - 1 - sx % per_byte) * bpp;
        let shift_dst = (per_byte - 1 - dx % per_byte) * bpp;
        let sample = (src[sx / per_byte] >> shift_src) & mask;
        dst[dx / per_byte] = (dst[dx / per_byte] & !(mask << shift_dst)) | (sample << shift_dst);
    }
}
fn read_tiff_spill_at<W: Read + Seek>(
    shared: &RefCell<&mut W>,
    offset: u64,
    buf: &mut [u8],
) -> Result<()> {
    let mut io = shared.borrow_mut();
    io.seek(SeekFrom::Start(offset))?;
    io.read_exact(buf)?;
    Ok(())
}
fn emit_physical_tiff_rows<W: Read + Seek>(
    shared: &RefCell<&mut W>,
    raw_start: u64,
    dimensions: (u32, u32),
    samples: (u8, u8),
    orientation: u16,
    band_limit: usize,
    mut cancel: impl FnMut() -> Result<()>,
    mut emit: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<()> {
    let (width, height) = dimensions;
    let (bits, channels) = samples;
    let (w, h) = (width as usize, height as usize);
    let bpp = usize::from(bits) * usize::from(channels);
    let stride = w
        .checked_mul(bpp)
        .ok_or("TIFF source row overflow")?
        .div_ceil(8);
    let (ow, oh) = if swaps_tiff_axes(orientation) {
        (h, w)
    } else {
        (w, h)
    };
    let out_stride = ow
        .checked_mul(bpp)
        .ok_or("TIFF oriented row overflow")?
        .div_ceil(8);
    let address = |y: usize, xbyte: usize| -> Result<u64> {
        raw_start
            .checked_add(
                (y as u64)
                    .checked_mul(stride as u64)
                    .ok_or("TIFF row offset overflow")?,
            )
            .and_then(|o| o.checked_add(xbyte as u64))
            .ok_or_else(|| "TIFF row offset overflow".into())
    };
    if !swaps_tiff_axes(orientation) {
        let mut src = vec![0u8; stride];
        let mut dst = vec![0u8; out_stride];
        for y in 0..h {
            if y.is_multiple_of(256) {
                cancel()?;
            }
            let sy = if matches!(orientation, 3 | 4) {
                h - 1 - y
            } else {
                y
            };
            read_tiff_spill_at(shared, address(sy, 0)?, &mut src)?;
            if matches!(orientation, 2 | 3) {
                dst.fill(0);
                for x in 0..w {
                    copy_tiff_pixel(&src, w - 1 - x, &mut dst, x, bpp);
                }
                emit(&mut dst)?;
            } else {
                emit(&mut src)?;
            }
        }
        return Ok(());
    }
    let band_rows = (band_limit / out_stride).max(1).min(oh);
    for band_y in (0..oh).step_by(band_rows) {
        cancel()?;
        let n = band_rows.min(oh - band_y);
        let min_x = if matches!(orientation, 7 | 8) {
            w - band_y - n
        } else {
            band_y
        };
        let first_byte = min_x.checked_mul(bpp).ok_or("TIFF source x overflow")? / 8;
        let last_byte = (min_x + n)
            .checked_mul(bpp)
            .ok_or("TIFF source x overflow")?
            .div_ceil(8);
        let first_x = first_byte * 8 / bpp;
        let mut slice = vec![0u8; last_byte - first_byte];
        let mut band = vec![
            0u8;
            out_stride
                .checked_mul(n)
                .ok_or("TIFF orientation band overflow")?
        ];
        for sy in 0..h {
            if sy.is_multiple_of(256) {
                cancel()?;
            }
            read_tiff_spill_at(shared, address(sy, first_byte)?, &mut slice)?;
            let dx = if matches!(orientation, 6 | 7) {
                h - 1 - sy
            } else {
                sy
            };
            for dy in 0..n {
                let yo = band_y + dy;
                let sx = if matches!(orientation, 7 | 8) {
                    w - 1 - yo
                } else {
                    yo
                };
                copy_tiff_pixel(
                    &slice,
                    sx - first_x,
                    &mut band[dy * out_stride..(dy + 1) * out_stride],
                    dx,
                    bpp,
                );
            }
        }
        for row in band.chunks_exact_mut(out_stride) {
            emit(row)?;
        }
    }
    Ok(())
}
struct TiffAppendWriter<'a, 'b, W> {
    io: &'a RefCell<&'b mut W>,
    end: &'a Cell<u64>,
}
impl<W: Write + Seek> Write for TiffAppendWriter<'_, '_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut io = self.io.borrow_mut();
        io.seek(SeekFrom::Start(self.end.get()))?;
        let n = io.write(bytes)?;
        self.end.set(
            self.end
                .get()
                .checked_add(n as u64)
                .ok_or_else(|| std::io::Error::other("TIFF append offset overflow"))?,
        );
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.io.borrow_mut().flush()
    }
}
fn encode_physical_tiff_stream<W: Read + Write + Seek>(
    sink: &mut W,
    raw_start: u64,
    raw_end: u64,
    dimensions: (u32, u32),
    samples: (u8, u8),
    orientation: u16,
    bilevel_gray: bool,
    compare_bilevel: bool,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<(u32, u32, TiffStreamCodec, StreamData)> {
    let (width, height) = dimensions;
    let (bits, channels) = samples;
    let (ow, oh) = if swaps_tiff_axes(orientation) {
        (height, width)
    } else {
        (width, height)
    };
    if bilevel_gray && bits == 1 && compare_bilevel {
        let stride = (ow as usize).div_ceil(8);
        let len = stride
            .checked_mul(oh as usize)
            .ok_or("TIFF bitmap too large")?;
        let mut bitmap = Vec::with_capacity(len);
        {
            let shared = RefCell::new(&mut *sink);
            emit_physical_tiff_rows(
                &shared,
                raw_start,
                (width, height),
                (bits, channels),
                orientation,
                8 * 1024 * 1024,
                &mut cancel,
                |row| {
                    row.iter_mut().for_each(|b| *b = !*b);
                    let tail = ow % 8;
                    if tail != 0 {
                        *row.last_mut().expect("nonempty TIFF row") &= 0xffu8 << (8 - tail);
                    }
                    bitmap.extend_from_slice(row);
                    Ok(())
                },
            )?;
        }
        sink.seek(SeekFrom::Start(raw_end))?;
        let mask = PbmP4Image {
            width: ow,
            height: oh,
            row_stride: stride,
            bitmap,
        };
        let (codec, data) = spill_tiff_bilevel_payload(&mask, sink, &mut cancel)?;
        return Ok((ow, oh, codec, data));
    }
    let end = Cell::new(raw_end);
    let codec = {
        let shared = RefCell::new(&mut *sink);
        let output = TiffAppendWriter {
            io: &shared,
            end: &end,
        };
        if bilevel_gray && bits == 1 && u16::try_from(ow).is_ok() {
            let mut g4 = evb_image_codecs::bilevel::G4RowEncoder::new(
                std::io::BufWriter::with_capacity(64 * 1024, output),
                ow,
                oh,
            )?;
            emit_physical_tiff_rows(
                &shared,
                raw_start,
                (width, height),
                (bits, channels),
                orientation,
                8 * 1024 * 1024,
                &mut cancel,
                |row| {
                    row.iter_mut().for_each(|b| *b = !*b);
                    let tail = ow % 8;
                    if tail != 0 {
                        let last = row.last_mut().expect("nonempty oriented row");
                        *last &= 0xffu8 << (8 - tail);
                    }
                    g4.write_row(row)
                },
            )?;
            g4.finish()?.flush()?;
            TiffStreamCodec::CcittG4
        } else {
            let predictor = bits > 1;
            let stride = usize::try_from(
                (u64::from(ow) * u64::from(bits) * u64::from(channels)).div_ceil(8),
            )?;
            let mut previous = vec![0u8; stride];
            let mut filtered = vec![0u8; stride];
            let mut z = flate2::write::ZlibEncoder::new(output, flate2::Compression::default());
            emit_physical_tiff_rows(
                &shared,
                raw_start,
                (width, height),
                (bits, channels),
                orientation,
                8 * 1024 * 1024,
                &mut cancel,
                |row| {
                    if predictor {
                        z.write_all(&[2])?;
                        for ((dst, &v), &p) in filtered.iter_mut().zip(row.iter()).zip(&previous) {
                            *dst = v.wrapping_sub(p);
                        }
                        z.write_all(&filtered)?;
                        previous.copy_from_slice(row);
                    } else {
                        z.write_all(row)?;
                    }
                    Ok(())
                },
            )?;
            z.finish()?.flush()?;
            TiffStreamCodec::Flate {
                predictor,
                invert: false,
            }
        }
    };
    sink.seek(SeekFrom::Start(end.get()))?;
    Ok((
        ow,
        oh,
        codec,
        StreamData {
            offset: raw_end,
            len: end.get() - raw_end,
        },
    ))
}

fn encode_physical_tiff_alpha_or_color<W: Read + Write + Seek>(
    sink: &mut W,
    raw_start: u64,
    append_start: u64,
    plan: &TiffStreamPlan,
    orientation: u16,
    alpha: bool,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<StreamData> {
    let width = if swaps_tiff_axes(orientation) {
        plan.height
    } else {
        plan.width
    };
    let channels = usize::from(plan.channels);
    let output_channels = if alpha { 1 } else { channels - 1 };
    let stride = (width as usize)
        .checked_mul(output_channels)
        .ok_or("TIFF oriented alpha row overflow")?;
    let end = Cell::new(append_start);
    {
        let shared = RefCell::new(&mut *sink);
        let output = TiffAppendWriter {
            io: &shared,
            end: &end,
        };
        let mut z = flate2::write::ZlibEncoder::new(output, flate2::Compression::default());
        let mut selected = vec![0u8; stride];
        let mut previous = vec![0u8; stride];
        let mut filtered = vec![0u8; stride];
        emit_physical_tiff_rows(
            &shared,
            raw_start,
            (plan.width, plan.height),
            (8, plan.channels),
            orientation,
            8 * 1024 * 1024,
            &mut cancel,
            |row| {
                for (dst, pixel) in selected
                    .chunks_exact_mut(output_channels)
                    .zip(row.chunks_exact(channels))
                {
                    if alpha {
                        dst[0] = pixel[channels - 1];
                    } else {
                        dst.copy_from_slice(&pixel[..channels - 1]);
                    }
                }
                z.write_all(&[2])?;
                for ((dst, &v), &p) in filtered.iter_mut().zip(&selected).zip(&previous) {
                    *dst = v.wrapping_sub(p);
                }
                z.write_all(&filtered)?;
                previous.copy_from_slice(&selected);
                Ok(())
            },
        )?;
        z.finish()?.flush()?;
    }
    sink.seek(SeekFrom::Start(end.get()))?;
    Ok(StreamData {
        offset: append_start,
        len: end.get() - append_start,
    })
}

pub(crate) fn decode_streamed_tiff_frame<R: BufRead + Seek, W: Read + Write + Seek>(
    decoder: &mut Decoder<R>,
    sink: &mut W,
    default_dpi: Option<u32>,
    limit: u64,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<StreamedTiffPage> {
    if decoder.find_tag_unsigned::<u16>(Tag::PhotometricInterpretation)? == Some(3) {
        return decode_palette_streamed_frame(decoder, sink, default_dpi, limit, cancel);
    }
    if matches!(
        decoder.find_tag_unsigned::<u16>(Tag::PhotometricInterpretation)?,
        Some(1 | 6)
    ) && decoder.find_tag_unsigned::<u16>(Tag::Compression)? == Some(7)
        && jpeg_tiff_stream_plan(decoder, limit)?.is_some()
    {
        return decode_jpeg_tiff_frame(decoder, sink, default_dpi, limit, cancel);
    }
    let plan = tiff_stream_plan(decoder, limit, &mut cancel)?
        .ok_or("TIFF frame does not fit bounded stream conversion")?;
    let orientation = read_tiff_orientation(decoder);
    let (dpi_x, dpi_y) = read_tiff_raw_dpi_axes(decoder).unwrap_or_else(|| {
        let dpi = f64::from(default_dpi.unwrap_or(DEFAULT_DPI));
        (dpi, dpi)
    });
    let profile_len = tiff_profile_len(decoder);
    let icc_profile = read_tiff_icc_profile(decoder, profile_len, plan.color_type);
    if orientation != 1 {
        let raw_start = sink.stream_position()?;
        stream_tiff_rows(decoder, &plan, &mut cancel, |row| {
            sink.write_all(row)?;
            Ok(())
        })?;
        let raw_end = sink.stream_position()?;
        if plan.alpha {
            let data = encode_physical_tiff_alpha_or_color(
                sink,
                raw_start,
                raw_end,
                &plan,
                orientation,
                false,
                &mut cancel,
            )?;
            let alpha_start = data
                .offset
                .checked_add(data.len)
                .ok_or("TIFF alpha append overflow")?;
            let alpha_data = encode_physical_tiff_alpha_or_color(
                sink,
                raw_start,
                alpha_start,
                &plan,
                orientation,
                true,
                &mut cancel,
            )?;
            let (width, height, dx, dy) = if swaps_tiff_axes(orientation) {
                (plan.height, plan.width, dpi_y, dpi_x)
            } else {
                (plan.width, plan.height, dpi_x, dpi_y)
            };
            return Ok(StreamedTiffPage {
                width,
                height,
                dpi_x: dx,
                dpi_y: dy,
                orientation: 1,
                color_space: if plan.channels == 2 {
                    TiffColorSpace::Gray
                } else {
                    TiffColorSpace::Rgb
                },
                icc_profile,
                bits_per_component: 8,
                codec: TiffStreamCodec::Flate {
                    predictor: true,
                    invert: false,
                },
                data,
                alpha: Some(TiffAlpha {
                    data: alpha_data,
                    bits_per_component: 8,
                    predictor: true,
                    associated: plan.associated,
                }),
            });
        }
        let (width, height, codec, data) = encode_physical_tiff_stream(
            sink,
            raw_start,
            raw_end,
            (plan.width, plan.height),
            (plan.bits, plan.channels),
            orientation,
            plan.bits == 1,
            plan.compare_bilevel,
            &mut cancel,
        )?;
        let (dx, dy) = if swaps_tiff_axes(orientation) {
            (dpi_y, dpi_x)
        } else {
            (dpi_x, dpi_y)
        };
        return Ok(StreamedTiffPage {
            width,
            height,
            dpi_x: dx,
            dpi_y: dy,
            orientation: 1,
            color_space: match plan.channels {
                1 => TiffColorSpace::Gray,
                3 => TiffColorSpace::Rgb,
                4 => TiffColorSpace::Cmyk,
                _ => unreachable!("validated TIFF channels"),
            },
            icc_profile,
            bits_per_component: plan.bits,
            codec,
            data,
            alpha: None,
        });
    }

    if plan.alpha {
        let data = write_tiff_alpha_or_color(decoder, &plan, sink, false, &mut cancel)?;
        let alpha_data = write_tiff_alpha_or_color(decoder, &plan, sink, true, &mut cancel)?;
        return Ok(StreamedTiffPage {
            width: plan.width,
            height: plan.height,
            dpi_x,
            dpi_y,
            orientation,
            color_space: if plan.channels == 2 {
                TiffColorSpace::Gray
            } else {
                TiffColorSpace::Rgb
            },
            icc_profile,
            bits_per_component: 8,
            codec: TiffStreamCodec::Flate {
                predictor: true,
                invert: false,
            },
            data,
            alpha: Some(TiffAlpha {
                data: alpha_data,
                bits_per_component: 8,
                predictor: true,
                associated: plan.associated,
            }),
        });
    }

    let offset = sink.stream_position()?;
    let direct_deflate = !plan.alpha
        && !plan.planar
        && plan.strips
        && plan.offsets.len() == 1
        && matches!(plan.compression, 8 | 32946)
        && plan.fill_order == 1
        && plan.predictor == 1
        && (plan.bits < 16 || plan.big_endian)
        // Every row is read before the one whole-page stream goes into the PDF unchanged.
        && stream_tiff_rows(decoder, &plan, &mut cancel, |_| Ok(()))?;
    let direct_g4 = if plan.strips
        && plan.offsets.len() == 1
        && plan.compression == 4
        && plan.fill_order == 1
        && plan.photometric == 0
    {
        let reader = decoder.inner();
        reader.seek(SeekFrom::Start(plan.offsets[0]))?;
        let mut rows = 0usize;
        let decoded = decode_g4_rows_stream(
            reader.take(plan.counts[0]).bytes(),
            plan.width,
            plan.height,
            |_| {
                rows += 1;
                if rows.is_multiple_of(256) {
                    cancel()?;
                }
                Ok(())
            },
        )?;
        decoded == plan.height as usize
    } else {
        false
    };
    let mut compact = None;
    let mut output_bits = plan.bits;
    if !direct_deflate && !direct_g4 && plan.compact_gray8 && icc_profile.is_none() {
        let len = usize::try_from(u64::from(plan.width) * u64::from(plan.height))?;
        let mut pixels = Vec::with_capacity(len);
        stream_tiff_rows(decoder, &plan, &mut cancel, |row| {
            if row.len() > len - pixels.len() {
                return Err("TIFF compact gray page exceeds admitted size".into());
            }
            pixels.extend_from_slice(row);
            Ok(())
        })?;
        if pixels.len() != len {
            return Err("TIFF compact gray page is incomplete".into());
        }
        output_bits = exact_gray_depth(&pixels);
        compact = Some(pixels);
    }

    let codec = if direct_deflate || direct_g4 {
        copy_whole_tiff_stream(decoder, &plan, sink, &mut cancel)?;
        if direct_g4 {
            TiffStreamCodec::CcittG4
        } else {
            TiffStreamCodec::Flate {
                predictor: false,
                invert: plan.photometric == 0,
            }
        }
    } else if output_bits == 1 && plan.compare_bilevel {
        let stride = (plan.width as usize).div_ceil(8);
        let len = stride
            .checked_mul(plan.height as usize)
            .ok_or(" TIFF bitmap too large")?;
        let mut bitmap = Vec::with_capacity(len);
        let mut packed = vec![0u8; stride];
        stream_tiff_output_rows(decoder, &plan, compact.as_deref_mut(), &mut cancel, |row| {
            let row = if output_bits != plan.bits {
                pack_exact_gray_row(row, output_bits, &mut packed);
                packed.as_mut_slice()
            } else {
                row
            };
            row.iter_mut().for_each(|b| *b = !*b);
            let tail = plan.width % 8;
            if tail != 0 {
                *row.last_mut().expect("nonempty TIFF row") &= 0xffu8 << (8 - tail);
            }
            bitmap.extend_from_slice(row);
            Ok(())
        })?;
        let mask = PbmP4Image {
            width: plan.width,
            height: plan.height,
            row_stride: stride,
            bitmap,
        };
        let (codec, _) = spill_tiff_bilevel_payload(&mask, sink, &mut cancel)?;
        codec
    } else if output_bits == 1 && !plan.prefer_flate && u16::try_from(plan.width).is_ok() {
        let output = std::io::BufWriter::with_capacity(64 * 1024, &mut *sink);
        let mut g4 = evb_image_codecs::bilevel::G4RowEncoder::new(output, plan.width, plan.height)?;
        let mut packed = vec![0u8; (plan.width as usize).div_ceil(8)];
        stream_tiff_output_rows(decoder, &plan, compact.as_deref_mut(), &mut cancel, |row| {
            let row = if output_bits != plan.bits {
                pack_exact_gray_row(row, output_bits, &mut packed);
                packed.as_mut_slice()
            } else {
                row
            };
            row.iter_mut().for_each(|b| *b = !*b);
            let tail = plan.width % 8;
            if tail != 0 {
                let last = row.last_mut().expect("nonempty TIFF row");
                *last &= 0xffu8 << (8 - tail);
            }
            g4.write_row(row)
        })?;
        g4.finish()?.flush()?;
        TiffStreamCodec::CcittG4
    } else {
        let predictor = output_bits > 1;
        let stride = usize::try_from(
            (u64::from(plan.width) * u64::from(output_bits) * u64::from(plan.channels)).div_ceil(8),
        )?;
        let mut previous = vec![0u8; stride];
        let mut filtered = vec![0u8; stride];
        let mut z = flate2::write::ZlibEncoder::new(&mut *sink, flate2::Compression::default());
        let mut packed = vec![0u8; stride];
        stream_tiff_output_rows(decoder, &plan, compact.as_deref_mut(), &mut cancel, |row| {
            let row = if output_bits != plan.bits {
                pack_exact_gray_row(row, output_bits, &mut packed);
                packed.as_mut_slice()
            } else {
                row
            };
            if predictor {
                z.write_all(&[2])?;
                for ((dst, &current), &prior) in filtered.iter_mut().zip(row.iter()).zip(&previous)
                {
                    *dst = current.wrapping_sub(prior);
                }
                z.write_all(&filtered)?;
                previous.copy_from_slice(row);
            } else {
                z.write_all(row)?;
            }
            Ok(())
        })?;
        z.finish()?;
        TiffStreamCodec::Flate {
            predictor,
            invert: false,
        }
    };
    let len = sink
        .stream_position()?
        .checked_sub(offset)
        .ok_or("TIFF stream position overflow")?;
    Ok(StreamedTiffPage {
        width: plan.width,
        height: plan.height,
        dpi_x,
        dpi_y,
        orientation,
        color_space: match plan.channels {
            1 => TiffColorSpace::Gray,
            3 => TiffColorSpace::Rgb,
            4 => TiffColorSpace::Cmyk,
            _ => unreachable!("validated TIFF channels"),
        },
        icc_profile,
        bits_per_component: output_bits,
        codec,
        data: StreamData { offset, len },
        alpha: None,
    })
}

struct PaletteStreamPlan {
    width: u32,
    height: u32,
    bits: u8,
    rows: u32,
    compression: u16,
    fill_order: u16,
    predictor: u16,
    big_endian: bool,
    strips: bool,
    chunk_width: u32,
    stored_stride: usize,
    across: u32,
    offsets: Vec<u64>,
    counts: Vec<u64>,
    colors: Vec<u16>,
    estimated_peak_bytes: u64,
    raw_spill_bytes: u64,
}
fn palette_stream_plan<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    limit: u64,
) -> Result<PaletteStreamPlan> {
    let (width, height) = decoder.dimensions()?;
    let bits = decoder
        .find_tag_unsigned::<u16>(Tag::BitsPerSample)?
        .unwrap_or(1);
    let compression = decoder
        .find_tag_unsigned::<u16>(Tag::Compression)?
        .unwrap_or(1);
    let fill_order = tiff_fill_order(decoder, compression)?;
    let predictor = decoder
        .find_tag_unsigned::<u16>(Tag::Predictor)?
        .unwrap_or(1);
    if width == 0
        || height == 0
        || !matches!(bits, 1 | 2 | 4 | 8 | 16)
        || is_tiff_planar(decoder)
        || decoder
            .find_tag_unsigned::<u16>(Tag::SamplesPerPixel)?
            .unwrap_or(1)
            != 1
        || !matches!(fill_order, 1 | 2)
        || !matches!(compression, 1 | 5 | 8 | 32773 | 32946)
        || !matches!(predictor, 1 | 2)
        || (predictor == 2 && (!matches!(bits, 8 | 16) || !matches!(compression, 5 | 8 | 32946)))
        || !decoder
            .find_tag_unsigned_vec::<u16>(Tag::ExtraSamples)?
            .unwrap_or_default()
            .is_empty()
    {
        return Err("Unsupported TIFF palette layout or compression for bounded streaming".into());
    }
    ensure_unsigned_tiff_samples(decoder, "streamed TIFF palette")?;
    let entries = 1usize << bits;
    let strips = decoder.get_chunk_type() == ChunkType::Strip;
    let (chunk_width, rows) = if strips {
        (
            width,
            decoder
                .find_tag_unsigned::<u32>(Tag::RowsPerStrip)?
                .unwrap_or(height)
                .min(height),
        )
    } else {
        decoder.chunk_dimensions()
    };
    if rows == 0 || chunk_width == 0 {
        return Err("TIFF palette chunk dimensions are zero".into());
    }
    let across = width.div_ceil(chunk_width);
    if across > 1 && !(u64::from(chunk_width) * u64::from(bits)).is_multiple_of(8) {
        return Err("TIFF palette tile boundary is not byte-aligned".into());
    }
    let chunks = height
        .div_ceil(rows)
        .checked_mul(across)
        .ok_or("TIFF palette chunk count overflow")?;
    // Even a one-pixel crop consumes a full padded tile row. Keep the exact
    // admitted stride for decoding, independent of the visible band width.
    let stored_stride = (u64::from(chunk_width) * u64::from(bits)).div_ceil(8);
    let map_len = entries * 3;
    // get_tag_u16_vec holds the expanded tag and the converted colors together.
    let map_bytes = map_len * (std::mem::size_of::<TiffIfdValue>() + std::mem::size_of::<u16>());
    let mut peak = u64::from(width)
        .saturating_mul(32)
        .saturating_add(u64::from(chunks).saturating_mul(64))
        .saturating_add(stored_stride)
        .saturating_add(map_bytes as u64)
        .saturating_add(tiff_profile_len(decoder))
        .saturating_add(2 * 1024 * 1024);
    if !strips {
        peak = peak.saturating_add(
            (u64::from(width) * u64::from(bits))
                .div_ceil(8)
                .saturating_mul(u64::from(rows)),
        );
    }
    if peak > limit || stored_stride > isize::MAX as u64 {
        return Err(crate::too_large_error(
            "TIFF palette row exceeds memory budget",
        ));
    }
    if decoder
        .image_ifd()
        .find_entry(Tag::ColorMap)
        .is_none_or(|map| map.count() != map_len as u64)
    {
        return Err("TIFF palette length does not match index depth".into());
    }
    let mut colors = decoder.get_tag_u16_vec(Tag::ColorMap)?;
    // Exception to the TIFF rule that a map holds 16-bit values. Old writers stored
    // 8-bit colours there. Like libtiff (`checkcmap` in `tif_getimage.c`), a map
    // with no entry above 255 in any of the three channels is read as 8-bit. A map
    // that really means such values would show an almost black page.
    if colors.iter().all(|&color| color < 256) {
        colors.iter_mut().for_each(|color| *color *= 257);
    }
    let orientation = read_tiff_orientation(decoder);
    let indexed = bits <= 8 && colors.iter().all(|&v| v.is_multiple_of(257));
    let (bpc, channels) = if indexed { (bits, 1u16) } else { (16u16, 3u16) };
    let raw_spill_bytes = if orientation != 1 {
        let ow = if swaps_tiff_axes(orientation) {
            height
        } else {
            width
        };
        let oh = if swaps_tiff_axes(orientation) {
            width
        } else {
            height
        };
        let stride = (u64::from(ow) * u64::from(bpc) * u64::from(channels)).div_ceil(8);
        peak = peak
            .saturating_add(stride.max(stride.saturating_mul(u64::from(oh)).min(8 * 1024 * 1024)))
            .saturating_add(stride.saturating_mul(4));
        (u64::from(width) * u64::from(bpc) * u64::from(channels))
            .div_ceil(8)
            .saturating_mul(u64::from(height))
    } else {
        0
    };
    if peak > limit {
        return Err(crate::too_large_error(
            "TIFF palette orientation exceeds memory budget".to_owned(),
        ));
    }
    let offsets = decoder.get_tag_u64_vec(if strips {
        Tag::StripOffsets
    } else {
        Tag::TileOffsets
    })?;
    let counts = decoder.get_tag_u64_vec(if strips {
        Tag::StripByteCounts
    } else {
        Tag::TileByteCounts
    })?;
    if offsets.len() != chunks as usize || counts.len() != offsets.len() {
        return Err("TIFF palette strip count mismatch".into());
    }
    let big_endian = decoder.byte_order() == tiff::tags::ByteOrder::BigEndian;
    let file_len = decoder.inner().seek(SeekFrom::End(0))?;
    if offsets
        .iter()
        .zip(&counts)
        .any(|(&o, &n)| n == 0 || o.checked_add(n).is_none_or(|end| end > file_len))
    {
        return Err("TIFF palette strip lies outside input".into());
    }
    Ok(PaletteStreamPlan {
        width,
        height,
        bits: bits as u8,
        rows,
        compression,
        fill_order,
        predictor,
        big_endian,
        strips,
        chunk_width,
        stored_stride: usize::try_from(stored_stride)?,
        across,
        offsets,
        counts,
        colors,
        estimated_peak_bytes: peak,
        raw_spill_bytes,
    })
}

fn palette_chunk_rows<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &PaletteStreamPlan,
    index: usize,
    rows: u32,
    mut emit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<bool> {
    let mut row = vec![0u8; plan.stored_stride];
    let consume = |row: &mut [u8]| -> Result<()> {
        if plan.bits == 16 {
            for index in 0..row.len() / 2 {
                let i = index * 2;
                let pair = [row[i], row[i + 1]];
                let mut value = if plan.big_endian {
                    u16::from_be_bytes(pair)
                } else {
                    u16::from_le_bytes(pair)
                };
                if plan.predictor == 2 && i >= 2 {
                    value = value.wrapping_add(u16::from_be_bytes([row[i - 2], row[i - 1]]));
                }
                row[i..i + 2].copy_from_slice(&value.to_be_bytes());
            }
        } else if plan.predictor == 2 {
            for i in 1..row.len() {
                row[i] = row[i].wrapping_add(row[i - 1]);
            }
        }
        emit(row)
    };
    let input = StoredChunk::open(
        decoder.inner(),
        plan.offsets[index],
        plan.counts[index],
        plan.fill_order,
    )?;
    match plan.compression {
        1 => raw_tiff_rows(input, &mut row, rows, consume)?,
        5 => lzw_tiff_rows(input, &mut row, rows, consume)?,
        32773 => packbits_tiff_rows(input, &mut row, rows, consume)?,
        _ => return deflate_tiff_rows(input, &mut row, rows, consume),
    }
    Ok(false)
}
/// Answers, like `stream_tiff_rows`, whether every strip was one Deflate stream of exactly its rows.
fn stream_palette_rows<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &PaletteStreamPlan,
    mut cancel: impl FnMut() -> Result<()>,
    mut emit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<bool> {
    if plan.strips {
        let (mut emitted, mut exact) = (0u32, true);
        for index in 0..plan.offsets.len() {
            cancel()?;
            let y = u32::try_from(index)?
                .checked_mul(plan.rows)
                .ok_or("TIFF palette row overflow")?;
            let rows = plan.rows.min(plan.height - y);
            exact &= palette_chunk_rows(decoder, plan, index, rows, |row| {
                emitted += 1;
                if emitted.is_multiple_of(256) {
                    cancel()?;
                }
                emit(row)
            })?;
        }
        return Ok(exact);
    }
    let stride = usize::try_from((u64::from(plan.width) * u64::from(plan.bits)).div_ceil(8))?;
    for band in 0..plan.height.div_ceil(plan.rows) {
        let h = plan.rows.min(plan.height - band * plan.rows);
        let mut band_rows = vec![
            0u8;
            stride
                .checked_mul(h as usize)
                .ok_or("TIFF palette tile band overflow")?
        ];
        for col in 0..plan.across {
            cancel()?;
            let x = col * plan.chunk_width;
            let w = plan.chunk_width.min(plan.width - x);
            let start = usize::try_from(u64::from(x) * u64::from(plan.bits) / 8)?;
            let visible = usize::try_from((u64::from(w) * u64::from(plan.bits)).div_ceil(8))?;
            let mut y = 0u32;
            palette_chunk_rows(
                decoder,
                plan,
                (band * plan.across + col) as usize,
                plan.rows,
                |row| {
                    if y < h {
                        let pos = y as usize * stride + start;
                        band_rows[pos..pos + visible].copy_from_slice(&row[..visible]);
                    }
                    y += 1;
                    if y.is_multiple_of(256) {
                        cancel()?;
                    }
                    Ok(())
                },
            )?;
        }
        for row in band_rows.chunks_exact(stride) {
            emit(row)?;
        }
    }
    Ok(false)
}

fn palette_index(row: &[u8], bits: u8, x: usize) -> usize {
    if bits == 16 {
        usize::from(u16::from_be_bytes([row[x * 2], row[x * 2 + 1]]))
    } else {
        let per_byte = 8 / usize::from(bits);
        let shift = (per_byte - 1 - x % per_byte) * usize::from(bits);
        usize::from((row[x / per_byte] >> shift) & ((1u16 << bits) - 1) as u8)
    }
}
fn decode_palette_streamed_frame<R: BufRead + Seek, W: Read + Write + Seek>(
    decoder: &mut Decoder<R>,
    sink: &mut W,
    default_dpi: Option<u32>,
    limit: u64,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<StreamedTiffPage> {
    let plan = palette_stream_plan(decoder, limit)?;
    let orientation = read_tiff_orientation(decoder);
    let (dx, dy) = read_tiff_raw_dpi_axes(decoder).unwrap_or_else(|| {
        let dpi = f64::from(default_dpi.unwrap_or(DEFAULT_DPI));
        (dpi, dpi)
    });
    let profile_len = tiff_profile_len(decoder);
    let icc_profile = read_tiff_icc_profile(decoder, profile_len, TiffColorType::RGB(16));
    let n = 1usize << plan.bits;
    let indexed = plan.bits <= 8 && plan.colors.iter().all(|&v| v.is_multiple_of(257));
    if orientation != 1 {
        let raw_start = sink.stream_position()?;
        let (bpc, channels, color_space) = if indexed {
            let lut = (0..n)
                .flat_map(|i| {
                    [
                        (plan.colors[i] / 257) as u8,
                        (plan.colors[n + i] / 257) as u8,
                        (plan.colors[2 * n + i] / 257) as u8,
                    ]
                })
                .collect();
            stream_palette_rows(decoder, &plan, &mut cancel, |row| {
                sink.write_all(row)?;
                Ok(())
            })?;
            (plan.bits, 1, TiffColorSpace::Indexed(lut))
        } else {
            let stride = (plan.width as usize)
                .checked_mul(6)
                .ok_or("TIFF palette RGB16 row overflow")?;
            let mut rgb = vec![0; stride];
            stream_palette_rows(decoder, &plan, &mut cancel, |row| {
                for (x, pixel) in rgb.chunks_exact_mut(6).enumerate() {
                    let i = palette_index(row, plan.bits, x);
                    for c in 0..3 {
                        pixel[c * 2..c * 2 + 2]
                            .copy_from_slice(&plan.colors[c * n + i].to_be_bytes());
                    }
                }
                sink.write_all(&rgb)?;
                Ok(())
            })?;
            (16, 3, TiffColorSpace::Rgb)
        };
        let raw_end = sink.stream_position()?;
        let (width, height, codec, data) = encode_physical_tiff_stream(
            sink,
            raw_start,
            raw_end,
            (plan.width, plan.height),
            (bpc, channels),
            orientation,
            false,
            false,
            &mut cancel,
        )?;
        let (dx, dy) = if swaps_tiff_axes(orientation) {
            (dy, dx)
        } else {
            (dx, dy)
        };
        return Ok(StreamedTiffPage {
            width,
            height,
            dpi_x: dx,
            dpi_y: dy,
            orientation: 1,
            color_space,
            icc_profile,
            bits_per_component: bpc,
            codec,
            data,
            alpha: None,
        });
    }
    let offset = sink.stream_position()?;
    let (color_space, bits, codec) = if indexed {
        let lut = (0..n)
            .flat_map(|i| {
                [
                    (plan.colors[i] / 257) as u8,
                    (plan.colors[n + i] / 257) as u8,
                    (plan.colors[2 * n + i] / 257) as u8,
                ]
            })
            .collect();
        if plan.strips
            && plan.offsets.len() == 1
            && matches!(plan.compression, 8 | 32946)
            && plan.fill_order == 1
            && plan.predictor == 1
            && stream_palette_rows(decoder, &plan, &mut cancel, |_| Ok(()))?
        {
            let reader = decoder.inner();
            reader.seek(SeekFrom::Start(plan.offsets[0]))?;
            let mut remaining = plan.counts[0];
            let mut buf = [0u8; 32 * 1024];
            while remaining > 0 {
                cancel()?;
                let n = remaining.min(buf.len() as u64) as usize;
                reader.read_exact(&mut buf[..n])?;
                sink.write_all(&buf[..n])?;
                remaining -= n as u64;
            }
        } else {
            let mut z = flate2::write::ZlibEncoder::new(&mut *sink, flate2::Compression::default());
            stream_palette_rows(decoder, &plan, &mut cancel, |row| {
                z.write_all(row)?;
                Ok(())
            })?;
            z.finish()?;
        }
        (
            TiffColorSpace::Indexed(lut),
            plan.bits,
            TiffStreamCodec::Flate {
                predictor: false,
                invert: false,
            },
        )
    } else {
        let stride = (plan.width as usize)
            .checked_mul(6)
            .ok_or("TIFF palette RGB16 row overflow")?;
        let mut rgb = vec![0; stride];
        let mut previous = vec![0; stride];
        let mut filtered = vec![0; stride];
        let mut z = flate2::write::ZlibEncoder::new(&mut *sink, flate2::Compression::default());
        stream_palette_rows(decoder, &plan, &mut cancel, |row| {
            for (x, pixel) in rgb.chunks_exact_mut(6).enumerate() {
                let i = palette_index(row, plan.bits, x);
                for c in 0..3 {
                    pixel[c * 2..c * 2 + 2].copy_from_slice(&plan.colors[c * n + i].to_be_bytes());
                }
            }
            z.write_all(&[2])?;
            for ((dst, &sample), &prior) in filtered.iter_mut().zip(&rgb).zip(&previous) {
                *dst = sample.wrapping_sub(prior);
            }
            z.write_all(&filtered)?;
            previous.copy_from_slice(&rgb);
            Ok(())
        })?;
        z.finish()?;
        (
            TiffColorSpace::Rgb,
            16,
            TiffStreamCodec::Flate {
                predictor: true,
                invert: false,
            },
        )
    };
    let len = sink
        .stream_position()?
        .checked_sub(offset)
        .ok_or("TIFF palette stream offset overflow")?;
    Ok(StreamedTiffPage {
        width: plan.width,
        height: plan.height,
        dpi_x: dx,
        dpi_y: dy,
        orientation,
        color_space,
        icc_profile,
        bits_per_component: bits,
        codec,
        data: StreamData { offset, len },
        alpha: None,
    })
}

struct JpegTiffStreamPlan {
    width: u32,
    height: u32,
    rows: u32,
    tile_width: Option<u32>,
    photo: u16,
    channels: u8,
    offsets: Vec<u64>,
    counts: Vec<u64>,
    tables: Vec<u8>,
    estimated_peak_bytes: u64,
    raw_spill_bytes: u64,
}
fn jpeg_default_values<R: Read + Seek>(
    decoder: &mut Decoder<R>,
    tag: Tag,
    expected: &[f64],
) -> Result<bool> {
    match decoder.find_tag(tag)? {
        None => Ok(true),
        Some(TiffIfdValue::List(values)) => Ok(values.len() == expected.len()
            && values.into_iter().zip(expected).all(|(v, e)| {
                tiff_resolution_value_to_f64(v).is_some_and(|x| (x - e).abs() < 1e-6)
            })),
        _ => Ok(false),
    }
}
fn jpeg_tiff_stream_plan<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    limit: u64,
) -> Result<Option<JpegTiffStreamPlan>> {
    let (width, height) = decoder.dimensions()?;
    let photo = decoder
        .find_tag_unsigned::<u16>(Tag::PhotometricInterpretation)?
        .unwrap_or(1);
    let channels = match photo {
        1 => 1u8,
        6 => 3u8,
        _ => return Ok(None),
    };
    if width == 0
        || height == 0
        || is_tiff_planar(decoder)
        || decoder
            .find_tag_unsigned::<u16>(Tag::SamplesPerPixel)?
            .unwrap_or(1)
            != u16::from(channels)
        || !decoder
            .find_tag_unsigned_vec::<u16>(Tag::BitsPerSample)?
            .unwrap_or_default()
            .iter()
            .all(|&b| b == 8)
        || !decoder
            .find_tag_unsigned_vec::<u16>(Tag::ExtraSamples)?
            .unwrap_or_default()
            .is_empty()
        || decoder
            .find_tag_unsigned::<u16>(Tag::Predictor)?
            .unwrap_or(1)
            != 1
    {
        return Ok(None);
    }
    ensure_unsigned_tiff_samples(decoder, "JPEG TIFF stream")?;
    if photo == 6
        && (!jpeg_default_values(decoder, Tag::Unknown(529), &[0.299, 0.587, 0.114])?
            || !jpeg_default_values(
                decoder,
                Tag::Unknown(532),
                &[0., 255., 128., 255., 128., 255.],
            )?
            || decoder
                .find_tag_unsigned::<u16>(Tag::Unknown(531))?
                .unwrap_or(1)
                != 1)
    {
        return Ok(None);
    }
    let (tile_width, rows) = if decoder.get_chunk_type() == ChunkType::Tile {
        let (w, h) = decoder.chunk_dimensions();
        (Some(w), h)
    } else {
        let rows = decoder
            .find_tag_unsigned::<u32>(Tag::RowsPerStrip)?
            .unwrap_or(height);
        (None, rows.min(height))
    };
    let chunk_width = tile_width.unwrap_or(width);
    if rows == 0 || chunk_width == 0 {
        return Err("JPEG TIFF chunk has zero size".into());
    }
    let chunks = height
        .div_ceil(rows)
        .checked_mul(width.div_ceil(chunk_width))
        .ok_or("JPEG TIFF chunk count overflow")?;
    let table_len = decoder
        .image_ifd()
        .find_entry(Tag::JPEGTables)
        .map_or(0, |v| v.count());
    let metadata = u64::from(chunks)
        .saturating_mul(64)
        .saturating_add(table_len.saturating_mul(4))
        .saturating_add(tiff_profile_len(decoder))
        .saturating_add(2 * 1024 * 1024);
    if metadata > limit {
        return Ok(None);
    }
    let (offsets_tag, counts_tag) = if tile_width.is_some() {
        (Tag::TileOffsets, Tag::TileByteCounts)
    } else {
        (Tag::StripOffsets, Tag::StripByteCounts)
    };
    let offsets = decoder.get_tag_u64_vec(offsets_tag)?;
    let counts = decoder.get_tag_u64_vec(counts_tag)?;
    if offsets.len() != chunks as usize || counts.len() != offsets.len() {
        return Err("JPEG TIFF chunk count mismatch".into());
    }
    let file_len = decoder.inner().seek(SeekFrom::End(0))?;
    if offsets
        .iter()
        .zip(&counts)
        .any(|(&o, &n)| n == 0 || o.checked_add(n).is_none_or(|end| end > file_len))
    {
        return Err("JPEG TIFF chunk outside input".into());
    }
    let largest = counts.iter().copied().max().unwrap_or(0);
    // The decoded chunk, the 16-bit coefficients a progressive scan keeps for it, the same again in
    // reserve, and the stored copies.
    let raw = u64::from(chunk_width)
        .saturating_mul(u64::from(rows))
        .saturating_mul(u64::from(channels));
    let mut estimated_peak_bytes = metadata
        // The previous and filtered rows span the whole image width.
        .saturating_add(u64::from(width) * u64::from(channels) * 2)
        .saturating_add(largest.saturating_mul(4))
        .saturating_add(raw.saturating_mul(5));
    if tile_width.is_some() {
        // Only one horizontal band is retained alongside the current tile.
        let band = u64::from(width)
            .saturating_mul(u64::from(rows.min(height)))
            .saturating_mul(u64::from(channels));
        estimated_peak_bytes = estimated_peak_bytes.saturating_add(band);
    }
    let orientation = read_tiff_orientation(decoder);
    let raw_spill_bytes = if orientation == 1 {
        0
    } else {
        let out_width = if swaps_tiff_axes(orientation) {
            height
        } else {
            width
        };
        let stride = u64::from(out_width) * u64::from(channels);
        estimated_peak_bytes = estimated_peak_bytes
            .saturating_add(stride.saturating_mul(4))
            .saturating_add(8 * 1024 * 1024);
        u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(u64::from(channels))
    };
    if estimated_peak_bytes > limit {
        return Ok(None);
    }
    let tables = if table_len == 0 {
        Vec::new()
    } else {
        decoder.get_tag_u8_vec(Tag::JPEGTables)?
    };
    if !tables.is_empty() && validate_jpeg_tables(&tables).is_err() {
        return Ok(None);
    }
    Ok(Some(JpegTiffStreamPlan {
        width,
        height,
        rows,
        tile_width,
        photo,
        channels,
        offsets,
        counts,
        tables,
        estimated_peak_bytes,
        raw_spill_bytes,
    }))
}
fn validate_jpeg_tables(tables: &[u8]) -> Result<()> {
    if tables.len() < 4 || !tables.starts_with(&[0xff, 0xd8]) || !tables.ends_with(&[0xff, 0xd9]) {
        return Err("Invalid JPEG TIFF tables framing".into());
    }
    let mut pos = 2usize;
    let end = tables.len() - 2;
    while pos < end {
        if tables[pos] != 0xff {
            return Err("JPEG TIFF table is not a marker".into());
        }
        while pos < end && tables[pos] == 0xff {
            pos += 1;
        }
        let marker = *tables.get(pos).ok_or("Missing JPEG TIFF table marker")?;
        pos += 1;
        if !matches!(marker, 0xdb | 0xc4 | 0xdd | 0xfe) {
            return Err("Unsupported marker in JPEG TIFF tables".into());
        }
        let header = tables
            .get(pos..pos + 2)
            .ok_or("JPEG TIFF table length missing")?;
        let len = u16::from_be_bytes([header[0], header[1]]) as usize;
        if len < 2 || pos.checked_add(len).is_none_or(|p| p > end) {
            return Err("JPEG TIFF table length invalid".into());
        }
        pos += len;
    }
    Ok(())
}
type DecodedJpegTiffChunk = (Vec<u8>, Vec<u8>, Option<Vec<u8>>, Option<bool>);
fn decode_jpeg_tiff_chunk<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &JpegTiffStreamPlan,
    index: usize,
    rows: u32,
) -> Result<DecodedJpegTiffChunk> {
    use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
    let count = usize::try_from(plan.counts[index])?;
    let mut stored = vec![0; count];
    let reader = decoder.inner();
    reader.seek(SeekFrom::Start(plan.offsets[index]))?;
    reader.read_exact(&mut stored)?;
    // Padding after the end marker is not picture; a chunk without the marker is cut off.
    let end = stored
        .windows(2)
        .rposition(|pair| pair == [0xff, 0xd9])
        .filter(|_| stored.starts_with(&[0xff, 0xd8]))
        .ok_or("Invalid JPEG TIFF chunk framing")?;
    stored.truncate(end + 2);
    let jpeg = if plan.tables.is_empty() {
        stored
    } else {
        let mut data = Vec::with_capacity(
            plan.tables
                .len()
                .checked_add(stored.len())
                .ok_or("JPEG TIFF stream size overflow")?,
        );
        data.extend_from_slice(&plan.tables[..plan.tables.len() - 2]);
        data.extend_from_slice(&stored[2..]);
        data
    };
    let meta = evb_image_codecs::jpeg::parse_jpeg_metadata(&jpeg)?;
    // The last of several strips may hold a full RowsPerStrip; the rows below the picture are dropped.
    let full = plan.offsets.len() > 1 && meta.height == plan.rows;
    let width = plan.tile_width.unwrap_or(plan.width);
    if meta.width != width || (meta.height != rows && !full) || meta.components != plan.channels {
        return Err("JPEG TIFF chunk frame differs from TIFF geometry".into());
    }
    let output = if plan.channels == 1 {
        ColorSpace::Luma
    } else {
        ColorSpace::RGB
    };
    let opts = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(width as usize)
        .set_max_height(meta.height as usize)
        .jpeg_set_out_colorspace(output);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(Cursor::new(&jpeg), opts);
    decoder
        .decode_headers()
        .map_err(|e| format!("Invalid JPEG TIFF headers: {e}"))?;
    let transform = match (plan.photo, decoder.input_colorspace()) {
        (1, Some(ColorSpace::Luma)) => None,
        (2, Some(ColorSpace::RGB)) => Some(false),
        (6, Some(ColorSpace::YCbCr)) => Some(true),
        _ => return Err("The JPEG data of this TIFF holds other colors than the TIFF says".into()),
    };
    let mut pixels = decoder
        .decode()
        .map_err(|e| format!("JPEG TIFF chunk is not decodable: {e}"))?;
    let stride = width as usize * plan.channels as usize;
    if pixels.len() != stride * meta.height as usize {
        return Err("Decoded JPEG TIFF chunk size differs".into());
    }
    pixels.truncate(stride * rows as usize);
    Ok((jpeg, pixels, meta.icc_profile, transform))
}
/// Decode one strip or a row of tiles. Edge tiles include padding on the right and bottom.
fn jpeg_tiff_band<R: BufRead + Seek>(
    decoder: &mut Decoder<R>,
    plan: &JpegTiffStreamPlan,
    band: u32,
    mut validate_profile: impl FnMut(Option<Vec<u8>>) -> Result<()>,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    let rows = plan.rows.min(plan.height - band * plan.rows);
    let Some(width) = plan.tile_width else {
        cancel()?;
        let (_, pixels, profile, _) = decode_jpeg_tiff_chunk(decoder, plan, band as usize, rows)?;
        validate_profile(profile)?;
        return Ok(pixels);
    };
    let channels = usize::from(plan.channels);
    let across = plan.width.div_ceil(width);
    let stride = plan.width as usize * channels;
    let mut pixels = vec![
        0;
        stride
            .checked_mul(rows as usize)
            .ok_or("JPEG TIFF band is too large")?
    ];
    for col in 0..across {
        cancel()?;
        let index = (band * across + col) as usize;
        let (_, tile, profile, _) = decode_jpeg_tiff_chunk(decoder, plan, index, plan.rows)?;
        validate_profile(profile)?;
        let start = (col * width) as usize * channels;
        let tile_stride = width as usize * channels;
        let visible = tile_stride.min(stride - start);
        for (dst, src) in pixels
            .chunks_exact_mut(stride)
            .zip(tile.chunks_exact(tile_stride))
        {
            dst[start..start + visible].copy_from_slice(&src[..visible]);
        }
    }
    Ok(pixels)
}

fn decode_jpeg_tiff_frame<R: BufRead + Seek, W: Read + Write + Seek>(
    decoder: &mut Decoder<R>,
    sink: &mut W,
    default_dpi: Option<u32>,
    limit: u64,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<StreamedTiffPage> {
    let plan = jpeg_tiff_stream_plan(decoder, limit)?
        .ok_or("JPEG TIFF frame cannot fit supported streaming conversion")?;
    let orientation = read_tiff_orientation(decoder);
    let (dx, dy) = read_tiff_raw_dpi_axes(decoder).unwrap_or_else(|| {
        let dpi = f64::from(default_dpi.unwrap_or(DEFAULT_DPI));
        (dpi, dpi)
    });
    let profile_len = tiff_profile_len(decoder);
    let color_type = if plan.channels == 1 {
        TiffColorType::Gray(8)
    } else {
        TiffColorType::RGB(8)
    };
    let mut icc = read_tiff_icc_profile(decoder, profile_len, color_type);
    let mut seen_jpeg_profile: Option<Option<Vec<u8>>> = None;
    let mut validate_profile = |profile: Option<Vec<u8>>| -> Result<()> {
        if let Some(p) = &profile {
            if !icc_profile_matches_channels(p, usize::from(plan.channels)) {
                return Err("JPEG TIFF ICC channels differ".into());
            }
            if let Some(tiff_icc) = &icc {
                if tiff_icc != p {
                    return Err("JPEG TIFF ICC profiles disagree".into());
                }
            } else {
                icc = Some(p.clone());
            }
        }
        if let Some(prior) = &seen_jpeg_profile {
            if prior != &profile {
                return Err("JPEG TIFF chunk ICC profiles disagree".into());
            }
        } else {
            seen_jpeg_profile = Some(profile);
        }
        Ok(())
    };
    let offset = sink.stream_position()?;
    let stride = plan.width as usize * plan.channels as usize;
    let (width, height, codec, data) = if plan.tile_width.is_none()
        && plan.offsets.len() == 1
        && orientation == 1
    {
        cancel()?;
        let (jpeg, _, profile, transform) = decode_jpeg_tiff_chunk(decoder, &plan, 0, plan.height)?;
        validate_profile(profile)?;
        sink.write_all(&jpeg)?;
        (
            plan.width,
            plan.height,
            TiffStreamCodec::Jpeg {
                color_transform: transform,
            },
            StreamData {
                offset,
                len: jpeg.len() as u64,
            },
        )
    } else if orientation != 1 {
        for band in 0..plan.height.div_ceil(plan.rows) {
            let pixels = jpeg_tiff_band(decoder, &plan, band, &mut validate_profile, &mut cancel)?;
            sink.write_all(&pixels)?;
        }
        let raw_end = sink.stream_position()?;
        encode_physical_tiff_stream(
            sink,
            offset,
            raw_end,
            (plan.width, plan.height),
            (8, plan.channels),
            orientation,
            false,
            false,
            &mut cancel,
        )?
    } else {
        let mut previous = vec![0u8; stride];
        let mut filtered = vec![0u8; stride];
        let mut z = flate2::write::ZlibEncoder::new(&mut *sink, flate2::Compression::default());
        for band in 0..plan.height.div_ceil(plan.rows) {
            let pixels = jpeg_tiff_band(decoder, &plan, band, &mut validate_profile, &mut cancel)?;
            for row in pixels.chunks_exact(stride) {
                z.write_all(&[2])?;
                for ((dst, &v), &p) in filtered.iter_mut().zip(row).zip(&previous) {
                    *dst = v.wrapping_sub(p);
                }
                z.write_all(&filtered)?;
                previous.copy_from_slice(row);
            }
        }
        z.finish()?;
        let len = sink
            .stream_position()?
            .checked_sub(offset)
            .ok_or("JPEG TIFF stream offset overflow")?;
        (
            plan.width,
            plan.height,
            TiffStreamCodec::Flate {
                predictor: true,
                invert: false,
            },
            StreamData { offset, len },
        )
    };
    let (dx, dy) = if swaps_tiff_axes(orientation) {
        (dy, dx)
    } else {
        (dx, dy)
    };
    Ok(StreamedTiffPage {
        width,
        height,
        dpi_x: dx,
        dpi_y: dy,
        orientation: 1,
        color_space: if plan.channels == 1 {
            TiffColorSpace::Gray
        } else {
            TiffColorSpace::Rgb
        },
        icc_profile: icc,
        bits_per_component: 8,
        codec,
        data,
        alpha: None,
    })
}
