use flate2::{Compress, Compression, FlushCompress, Status};
use std::{
    cell::RefCell,
    fmt,
    io::{self, Write},
};

use crate::Result;

const COMPRESS_OUT_BUF_BYTES: usize = 32 * 1024;

struct ReusableCompress {
    compress: Compress,
    out_buf: Vec<u8>,
}

thread_local! {
    static ZLIB_COMPRESS: RefCell<Option<ReusableCompress>> = const { RefCell::new(None) };
}

struct CompressGuard(Option<ReusableCompress>);

impl CompressGuard {
    fn acquire() -> Self {
        let mut state = ZLIB_COMPRESS
            .with(|slot| slot.borrow_mut().take())
            .unwrap_or_else(|| ReusableCompress {
                compress: Compress::new(Compression::default(), true),
                out_buf: vec![0u8; COMPRESS_OUT_BUF_BYTES],
            });
        state.compress.reset();
        Self(Some(state))
    }

    fn parts_mut(&mut self) -> (&mut Compress, &mut [u8]) {
        let state = self.0.as_mut().expect("compress state present until drop");
        (&mut state.compress, &mut state.out_buf)
    }
}

impl Drop for CompressGuard {
    fn drop(&mut self) {
        if let Some(state) = self.0.take() {
            let _ = ZLIB_COMPRESS.try_with(|slot| {
                *slot.borrow_mut() = Some(state);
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

fn write_up_filtered_slices<W: Write>(
    mut writer: W,
    pixels: &[u8],
    bytes_per_row: usize,
    height: usize,
) -> io::Result<W> {
    let mut guard = CompressGuard::acquire();
    let (compress, out_buf) = guard.parts_mut();
    let mut filtered_row = vec![0u8; bytes_per_row];
    for y in 0..height {
        let src_row = y * bytes_per_row;
        let current = &pixels[src_row..src_row + bytes_per_row];
        compress_chunk(compress, out_buf, &mut writer, &[2])?;
        if y == 0 {
            compress_chunk(compress, out_buf, &mut writer, current)?;
        } else {
            let previous = &pixels[src_row - bytes_per_row..src_row];
            for ((dst, &cur), &prev) in filtered_row.iter_mut().zip(current).zip(previous) {
                *dst = cur.wrapping_sub(prev);
            }
            compress_chunk(compress, out_buf, &mut writer, &filtered_row)?;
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
    let (compress, out_buf) = guard.parts_mut();
    let mut current_row = vec![0u8; width];
    let mut previous_row = vec![0u8; width];
    let mut filtered_row = vec![0u8; width];

    for y in 0..height {
        let src_row = &pixels[y * width * 3..(y + 1) * width * 3];
        for (gray, rgb) in current_row.iter_mut().zip(src_row.chunks_exact(3)) {
            *gray = rgb[0];
        }

        compress_chunk(compress, out_buf, &mut writer, &[2])?;
        if y == 0 {
            compress_chunk(compress, out_buf, &mut writer, &current_row)?;
        } else {
            for ((dst, &cur), &prev) in filtered_row.iter_mut().zip(&current_row).zip(&previous_row)
            {
                *dst = cur.wrapping_sub(prev);
            }
            compress_chunk(compress, out_buf, &mut writer, &filtered_row)?;
        }

        std::mem::swap(&mut current_row, &mut previous_row);
    }

    finish_compress(compress, out_buf, &mut writer)?;
    Ok(writer)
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
