use flate2::{Compress, Compression, FlushCompress, Status};
use std::{
    cell::RefCell,
    fmt,
    io::{self, Write},
};

use crate::Result;

const COMPRESS_OUT_BUF_BYTES: usize = 32 * 1024;
const COMPRESS_STAGE_BUF_BYTES: usize = 32 * 1024;

struct ReusableCompress {
    compress: Compress,
    out_buf: Vec<u8>,
    stage_buf: Vec<u8>,
}

thread_local! {
    static ZLIB_COMPRESS: RefCell<Option<ReusableCompress>> = const { RefCell::new(None) };
    static ZLIB_COMPRESS_BEST: RefCell<Option<ReusableCompress>> = const { RefCell::new(None) };
}

struct CompressGuard {
    state: Option<ReusableCompress>,
    best: bool,
}

impl CompressGuard {
    fn acquire() -> Self {
        let mut state = ZLIB_COMPRESS
            .with(|slot| slot.borrow_mut().take())
            .unwrap_or_else(|| ReusableCompress {
                compress: Compress::new(Compression::default(), true),
                out_buf: vec![0u8; COMPRESS_OUT_BUF_BYTES],
                stage_buf: vec![0u8; COMPRESS_STAGE_BUF_BYTES],
            });
        state.compress.reset();
        Self {
            state: Some(state),
            best: false,
        }
    }

    fn acquire_best() -> Self {
        let mut state = ZLIB_COMPRESS_BEST
            .with(|slot| slot.borrow_mut().take())
            .unwrap_or_else(|| ReusableCompress {
                compress: Compress::new(Compression::best(), true),
                out_buf: vec![0u8; COMPRESS_OUT_BUF_BYTES],
                stage_buf: Vec::new(),
            });
        state.compress.reset();
        Self {
            state: Some(state),
            best: true,
        }
    }

    fn parts_mut(&mut self) -> (&mut Compress, &mut [u8], &mut [u8]) {
        let state = self
            .state
            .as_mut()
            .expect("compress state present until drop");
        (
            &mut state.compress,
            &mut state.out_buf,
            &mut state.stage_buf,
        )
    }
}

impl Drop for CompressGuard {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            let slot = if self.best {
                &ZLIB_COMPRESS_BEST
            } else {
                &ZLIB_COMPRESS
            };
            let _ = slot.try_with(|cell| {
                *cell.borrow_mut() = Some(state);
            });
        }
    }
}

fn compress_chunk<W: Write>(
    compress: &mut Compress,
    out_buf: &mut [u8],
    writer: &mut W,
    mut input: &[u8],
) -> io::Result<()> {
    while !input.is_empty() {
        let before_in = compress.total_in();
        let before_out = compress.total_out();
        let status = compress
            .compress(input, out_buf, FlushCompress::None)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
        let consumed = (compress.total_in() - before_in) as usize;
        let produced = (compress.total_out() - before_out) as usize;
        if produced > 0 {
            writer.write_all(&out_buf[..produced])?;
        }
        input = &input[consumed..];
        if consumed == 0 && produced == 0 && matches!(status, Status::StreamEnd) {
            break;
        }
    }
    Ok(())
}

fn finish_compress<W: Write>(
    compress: &mut Compress,
    out_buf: &mut [u8],
    writer: &mut W,
) -> io::Result<()> {
    loop {
        let before_out = compress.total_out();
        let status = compress
            .compress(&[], out_buf, FlushCompress::Finish)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
        let produced = (compress.total_out() - before_out) as usize;
        if produced > 0 {
            writer.write_all(&out_buf[..produced])?;
        }
        if matches!(status, Status::StreamEnd) || produced == 0 {
            return Ok(());
        }
    }
}

#[derive(Debug)]
struct FlateBudgetExceeded;

impl fmt::Display for FlateBudgetExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("flate output reached byte limit")
    }
}

impl std::error::Error for FlateBudgetExceeded {}

struct BoundedFlateWriter {
    buf: Vec<u8>,
    /// Strict upper bound: output must stay strictly smaller than `max_bytes`.
    max_bytes: usize,
    exceeded: bool,
}

impl BoundedFlateWriter {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_bytes,
            exceeded: false,
        }
    }

    fn into_inner(self) -> Vec<u8> {
        self.buf
    }
}

impl Write for BoundedFlateWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.exceeded || self.buf.len().saturating_add(data.len()) >= self.max_bytes {
            self.exceeded = true;
            return Err(io::Error::other(FlateBudgetExceeded));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn is_budget_exceeded(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.is::<FlateBudgetExceeded>())
}

fn finish_bounded(
    result: io::Result<BoundedFlateWriter>,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>> {
    match result {
        Ok(writer) => {
            let mut compressed = writer.into_inner();
            if compressed.len() >= max_bytes {
                return Ok(None);
            }
            compressed.shrink_to_fit();
            Ok(Some(compressed))
        }
        Err(err) if is_budget_exceeded(&err) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

#[inline]
fn up_filter_row(dst: &mut [u8], current: &[u8], previous: &[u8]) {
    debug_assert_eq!(dst.len(), current.len());
    debug_assert_eq!(dst.len(), previous.len());
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vld1q_u8, vst1q_u8, vsubq_u8};
        let n = dst.len();
        let mut i = 0usize;
        let dp = dst.as_mut_ptr();
        let cp = current.as_ptr();
        let pp = previous.as_ptr();
        // SAFETY: NEON is baseline on aarch64; `i + 32 <= n` and `i + 16 <= n`
        // keep all loads and stores within the equal-length slices.
        unsafe {
            while i + 32 <= n {
                let c0 = vld1q_u8(cp.add(i));
                let p0 = vld1q_u8(pp.add(i));
                let c1 = vld1q_u8(cp.add(i + 16));
                let p1 = vld1q_u8(pp.add(i + 16));
                vst1q_u8(dp.add(i), vsubq_u8(c0, p0));
                vst1q_u8(dp.add(i + 16), vsubq_u8(c1, p1));
                i += 32;
            }
            if i + 16 <= n {
                let c0 = vld1q_u8(cp.add(i));
                let p0 = vld1q_u8(pp.add(i));
                vst1q_u8(dp.add(i), vsubq_u8(c0, p0));
                i += 16;
            }
        }
        for ((d, &c), &p) in dst[i..].iter_mut().zip(&current[i..]).zip(&previous[i..]) {
            *d = c.wrapping_sub(p);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for ((d, &c), &p) in dst.iter_mut().zip(current).zip(previous) {
            *d = c.wrapping_sub(p);
        }
    }
}

#[inline]
pub(crate) fn extract_rgb_channel0(dst: &mut [u8], src_rgb: &[u8]) {
    debug_assert_eq!(src_rgb.len(), dst.len() * 3);
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vld3q_u8, vst1q_u8};
        let n = dst.len();
        let mut i = 0usize;
        let dp = dst.as_mut_ptr();
        let sp = src_rgb.as_ptr();
        // SAFETY: NEON is baseline on aarch64; `i + 16 <= n` implies
        // `(i + 16) * 3 <= src_rgb.len()`.
        unsafe {
            while i + 16 <= n {
                let px = vld3q_u8(sp.add(i * 3));
                vst1q_u8(dp.add(i), px.0);
                i += 16;
            }
        }
        for (d, rgb) in dst[i..].iter_mut().zip(src_rgb[i * 3..].chunks_exact(3)) {
            *d = rgb[0];
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for (d, rgb) in dst.iter_mut().zip(src_rgb.chunks_exact(3)) {
            *d = rgb[0];
        }
    }
}

#[inline]
fn up_filter_rgb_channel0(dst: &mut [u8], cur_rgb: &[u8], prev_rgb: &[u8]) {
    debug_assert_eq!(cur_rgb.len(), dst.len() * 3);
    debug_assert_eq!(prev_rgb.len(), dst.len() * 3);
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vld3q_u8, vst1q_u8, vsubq_u8};
        let n = dst.len();
        let mut i = 0usize;
        let dp = dst.as_mut_ptr();
        let cp = cur_rgb.as_ptr();
        let pp = prev_rgb.as_ptr();
        // SAFETY: NEON is baseline on aarch64; `i + 16 <= n` keeps all 48-byte
        // loads and 16-byte stores inside slice bounds.
        unsafe {
            while i + 16 <= n {
                let c = vld3q_u8(cp.add(i * 3));
                let p = vld3q_u8(pp.add(i * 3));
                vst1q_u8(dp.add(i), vsubq_u8(c.0, p.0));
                i += 16;
            }
        }
        for ((d, cur), prev) in dst[i..]
            .iter_mut()
            .zip(cur_rgb[i * 3..].chunks_exact(3))
            .zip(prev_rgb[i * 3..].chunks_exact(3))
        {
            *d = cur[0].wrapping_sub(prev[0]);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for ((d, cur), prev) in dst
            .iter_mut()
            .zip(cur_rgb.chunks_exact(3))
            .zip(prev_rgb.chunks_exact(3))
        {
            *d = cur[0].wrapping_sub(prev[0]);
        }
    }
}

fn write_up_filtered_slices<W: Write>(
    mut writer: W,
    pixels: &[u8],
    bytes_per_row: usize,
    height: usize,
) -> io::Result<W> {
    let mut guard = CompressGuard::acquire();
    let (compress, out_buf, stage_buf) = guard.parts_mut();
    let mut wide_row = if bytes_per_row > stage_buf.len() {
        vec![0u8; bytes_per_row]
    } else {
        Vec::new()
    };
    let filtered_row: &mut [u8] = if bytes_per_row <= stage_buf.len() {
        &mut stage_buf[..bytes_per_row]
    } else {
        &mut wide_row
    };
    for y in 0..height {
        let src_row = y * bytes_per_row;
        let current = &pixels[src_row..src_row + bytes_per_row];
        compress_chunk(compress, out_buf, &mut writer, &[2])?;
        if y == 0 {
            compress_chunk(compress, out_buf, &mut writer, current)?;
        } else {
            let previous = &pixels[src_row - bytes_per_row..src_row];
            up_filter_row(filtered_row, current, previous);
            compress_chunk(compress, out_buf, &mut writer, filtered_row)?;
        }
    }
    finish_compress(compress, out_buf, &mut writer)?;
    Ok(writer)
}

fn write_up_filtered_rgb_grayscale<W: Write>(
    mut writer: W,
    pixels: &[u8],
    width: usize,
    height: usize,
) -> io::Result<W> {
    let mut guard = CompressGuard::acquire();
    let (compress, out_buf, stage_buf) = guard.parts_mut();
    let mut wide_row = if width > stage_buf.len() {
        vec![0u8; width]
    } else {
        Vec::new()
    };
    let filtered_row: &mut [u8] = if width <= stage_buf.len() {
        &mut stage_buf[..width]
    } else {
        &mut wide_row
    };
    let rgb_stride = width * 3;
    for y in 0..height {
        let src_off = y * rgb_stride;
        let cur_rgb = &pixels[src_off..src_off + rgb_stride];
        compress_chunk(compress, out_buf, &mut writer, &[2])?;
        if y == 0 {
            extract_rgb_channel0(filtered_row, cur_rgb);
        } else {
            let prev_rgb = &pixels[src_off - rgb_stride..src_off];
            up_filter_rgb_channel0(filtered_row, cur_rgb, prev_rgb);
        }
        compress_chunk(compress, out_buf, &mut writer, filtered_row)?;
    }

    finish_compress(compress, out_buf, &mut writer)?;
    Ok(writer)
}

pub(crate) fn deflate_best_bytes(data: &[u8]) -> Result<Vec<u8>> {
    let mut guard = CompressGuard::acquire_best();
    let (compress, out_buf, _) = guard.parts_mut();
    let mut writer = Vec::new();
    compress_chunk(compress, out_buf, &mut writer, data)?;
    finish_compress(compress, out_buf, &mut writer)?;
    writer.shrink_to_fit();
    Ok(writer)
}

pub(crate) fn deflate_constant_up_filtered_rows(first_row: &[u8], height: u32) -> Result<Vec<u8>> {
    let mut guard = CompressGuard::acquire();
    let (compress, out_buf, stage_buf) = guard.parts_mut();
    let mut writer = Vec::new();
    let row_bytes = first_row.len();
    let wide_zero = if row_bytes > stage_buf.len() {
        vec![0u8; row_bytes]
    } else {
        Vec::new()
    };
    let zero_delta: &[u8] = if row_bytes <= stage_buf.len() {
        stage_buf[..row_bytes].fill(0);
        &stage_buf[..row_bytes]
    } else {
        &wide_zero
    };
    for row in 0..height {
        compress_chunk(compress, out_buf, &mut writer, &[2])?;
        compress_chunk(
            compress,
            out_buf,
            &mut writer,
            if row == 0 { first_row } else { zero_delta },
        )?;
    }
    finish_compress(compress, out_buf, &mut writer)?;
    Ok(writer)
}

// Independent raw deflate blocks, byte-aligned with sync flush. The Up predictor
// crosses block boundaries. One final empty block and checksum close the zlib stream.
pub(crate) fn parallel_rows(pixels: &[u8], stride: usize) -> io::Result<Vec<u8>> {
    use scan_primitives::parallel::{current_num_threads, prelude::*};
    use zlib_rs::adler32::{adler32, adler32_combine};
    let workers = current_num_threads();
    let block = ((2 << 20) / stride).max(1) * stride;
    let mut out = vec![0x78, 0x9c];
    let mut check = 1;
    for (n, batch) in pixels.chunks(block * workers).enumerate() {
        let blocks = batch
            .par_chunks(block)
            .enumerate()
            .map(|(i, chunk)| {
                let mut encoder = Compress::new(Compression::default(), false);
                let mut buf = vec![0; COMPRESS_OUT_BUF_BYTES];
                let mut bytes = Vec::new();
                let mut filtered = vec![2; stride + 1];
                let mut sum = 1;
                for (j, row) in chunk.chunks_exact(stride).enumerate() {
                    let at = (n * workers + i) * block + j * stride;
                    if at == 0 {
                        filtered[1..].copy_from_slice(row);
                    } else {
                        up_filter_row(&mut filtered[1..], row, &pixels[at - stride..at]);
                    }
                    sum = adler32(sum, &filtered);
                    compress_chunk(&mut encoder, &mut buf, &mut bytes, &filtered)?;
                }
                // Keep requesting Sync if pending data filled the output buffer
                // before the byte-aligned empty block could be emitted.
                loop {
                    let before = encoder.total_out();
                    encoder.compress(&[], &mut buf, FlushCompress::Sync)?;
                    let len = (encoder.total_out() - before) as usize;
                    bytes.extend_from_slice(&buf[..len]);
                    if len < buf.len() {
                        break;
                    }
                }
                Ok((bytes, sum, chunk.len() + chunk.len() / stride))
            })
            .collect::<io::Result<Vec<_>>>()?;
        for (bytes, sum, len) in blocks {
            out.extend_from_slice(&bytes);
            check = adler32_combine(check, sum, len as u64);
        }
    }
    out.extend_from_slice(&[3, 0]);
    out.extend_from_slice(&check.to_be_bytes());
    out.shrink_to_fit();
    Ok(out)
}

pub(crate) fn deflate_up_filtered_slices(
    pixels: &[u8],
    bytes_per_row: usize,
    height: usize,
) -> Result<Vec<u8>> {
    let mut compressed = write_up_filtered_slices(Vec::new(), pixels, bytes_per_row, height)?;
    compressed.shrink_to_fit();
    Ok(compressed)
}

pub(crate) fn deflate_up_filtered_slices_if_smaller(
    pixels: &[u8],
    bytes_per_row: usize,
    height: usize,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>> {
    if max_bytes == 0 {
        return Ok(None);
    }
    finish_bounded(
        write_up_filtered_slices(
            BoundedFlateWriter::new(max_bytes),
            pixels,
            bytes_per_row,
            height,
        ),
        max_bytes,
    )
}

pub(crate) fn deflate_up_filtered_rgb_grayscale(
    pixels: &[u8],
    width: usize,
    height: usize,
) -> Result<Vec<u8>> {
    let mut compressed = write_up_filtered_rgb_grayscale(Vec::new(), pixels, width, height)?;
    compressed.shrink_to_fit();
    Ok(compressed)
}

pub(crate) fn deflate_up_filtered_rgb_grayscale_if_smaller(
    pixels: &[u8],
    width: usize,
    height: usize,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>> {
    if max_bytes == 0 {
        return Ok(None);
    }
    finish_bounded(
        write_up_filtered_rgb_grayscale(BoundedFlateWriter::new(max_bytes), pixels, width, height),
        max_bytes,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    #[test]
    fn deflates_up_filtered_rows() {
        let compressed = deflate_up_filtered_slices(&[1, 2, 3, 4, 6, 8], 3, 2).unwrap();

        assert_eq!(inflate(&compressed), vec![2, 1, 2, 3, 2, 3, 4, 5]);
    }

    #[test]
    fn bounded_deflate_matches_uncapped_when_strictly_smaller_and_aborts_at_limit() {
        let width = 64;
        let height = 64;
        let mut noisy = vec![0u8; width * height * 3];
        let mut state: u32 = 0x1234_5678;
        for byte in &mut noisy {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (state >> 24) as u8;
        }

        let uncapped = deflate_up_filtered_slices(&noisy, width * 3, height).unwrap();
        assert_eq!(
            deflate_up_filtered_slices_if_smaller(&noisy, width * 3, height, 0).unwrap(),
            None
        );
        assert_eq!(
            deflate_up_filtered_slices_if_smaller(&noisy, width * 3, height, uncapped.len() / 4)
                .unwrap(),
            None
        );
        assert_eq!(
            deflate_up_filtered_slices_if_smaller(&noisy, width * 3, height, uncapped.len())
                .unwrap(),
            None
        );
        assert_eq!(
            deflate_up_filtered_slices_if_smaller(&noisy, width * 3, height, uncapped.len() + 1)
                .unwrap()
                .as_deref(),
            Some(uncapped.as_slice())
        );

        let mut gray_rgb = vec![0u8; width * height * 3];
        for px in gray_rgb.chunks_exact_mut(3) {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let v = (state >> 24) as u8;
            px[0] = v;
            px[1] = v;
            px[2] = v;
        }
        let uncapped_gray = deflate_up_filtered_rgb_grayscale(&gray_rgb, width, height).unwrap();
        assert_eq!(
            deflate_up_filtered_rgb_grayscale_if_smaller(&gray_rgb, width, height, 0).unwrap(),
            None
        );
        assert_eq!(
            deflate_up_filtered_rgb_grayscale_if_smaller(
                &gray_rgb,
                width,
                height,
                uncapped_gray.len()
            )
            .unwrap(),
            None
        );
        assert_eq!(
            deflate_up_filtered_rgb_grayscale_if_smaller(
                &gray_rgb,
                width,
                height,
                uncapped_gray.len() + 1
            )
            .unwrap()
            .as_deref(),
            Some(uncapped_gray.as_slice())
        );
    }

    #[test]
    fn reusable_up_filter_matches_zlib_encoder_write_boundaries_byte_for_byte() {
        let width = 256usize;
        let height = 2343usize;
        let mut pixels = vec![0u8; width * height];
        for y in 0..height {
            for x in 0..width {
                pixels[y * width + x] =
                    ((17 * x + 13 * y + (x % 4 + y % 7) * (x % 7 + y % 9)) & 255) as u8;
            }
        }

        let mut reference = flate2::write::ZlibEncoder::new(Vec::new(), Compression::default());
        let mut filtered_row = vec![0u8; width];
        for y in 0..height {
            let src_row = y * width;
            let current = &pixels[src_row..src_row + width];
            reference.write_all(&[2]).unwrap();
            if y == 0 {
                reference.write_all(current).unwrap();
            } else {
                let previous = &pixels[src_row - width..src_row];
                for ((dst, &cur), &prev) in filtered_row.iter_mut().zip(current).zip(previous) {
                    *dst = cur.wrapping_sub(prev);
                }
                reference.write_all(&filtered_row).unwrap();
            }
        }
        let expected = reference.finish().unwrap();
        let actual = deflate_up_filtered_slices(&pixels, width, height).unwrap();
        assert_eq!(actual, expected);
    }

    fn inflate(bytes: &[u8]) -> Vec<u8> {
        let mut decoder = ZlibDecoder::new(bytes);
        let mut inflated = Vec::new();
        decoder.read_to_end(&mut inflated).unwrap();
        inflated
    }
}
