use crate::{
    image, name_has_extension, pdf, tiff_io, too_large_error, validate_image_page_width_points,
    Result, DEFAULT_MAX_IMAGE_PIXELS,
};
use evb_native_support::{
    batch::{decoded_batch_budget, run_ordered_batch, BatchOutput, BatchStep},
    job::{Host, Input, InputProgress},
    NativeError, NativeErrorEnvelope,
};
use std::{io::Write, path::Path};

const MAX_PARALLEL_TIFF_BYTES: u64 = 64 * 1024 * 1024;
const DEFAULT_MAX_IMAGE_INPUT_BYTES: u64 = 512 * 1024 * 1024;
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
const DESKTOP_HARD_MAX_IMAGE_PIXELS: u64 = 512_000_000;

/// Desktop combines scale pixel and file-size ceilings with the host's
/// `memoryMb` budget so legal high-resolution photos/scans are admitted while
/// keeping WASM and Android on their existing fixed ceilings.
fn combine_limits(host: &impl Host) -> (u64, u64) {
    #[cfg(any(target_family = "wasm", target_os = "android"))]
    {
        let _ = host;
        (DEFAULT_MAX_IMAGE_PIXELS, DEFAULT_MAX_IMAGE_INPUT_BYTES)
    }
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    {
        let memory_mb = host.memory_mb().unwrap_or(2048);
        let memory_bytes = (memory_mb as u64).saturating_mul(1024 * 1024);
        let max_pixels =
            (memory_bytes / 16).clamp(DEFAULT_MAX_IMAGE_PIXELS, DESKTOP_HARD_MAX_IMAGE_PIXELS);
        let max_input_bytes = (memory_bytes / 2).max(DEFAULT_MAX_IMAGE_INPUT_BYTES);
        (max_pixels, max_input_bytes)
    }
}

fn decoded_image_weight(
    name: &str,
    data: &[u8],
    max_pixels: u64,
    budget_bytes: u64,
) -> Option<u64> {
    #[cfg(target_family = "wasm")]
    {
        let _ = (name, max_pixels, budget_bytes);
        Some(data.len() as u64)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        if name_has_extension(name, &["tif", "tiff"]) {
            let (weight, profile_bytes) =
                tiff_io::probe_tiff_decoded_bytes(data, tiff_io::DEFAULT_MAX_TIFF_FRAMES);
            // A small TIFF may reference the same ICC data in many frames.
            // Stream such a book rather than retain copies beyond the batch budget.
            return (profile_bytes == 0 || weight <= budget_bytes).then_some(weight);
        }
        let ext = Path::new(name)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        Some(
            image::estimate_image_bytes_decode_bytes(
                ext,
                data,
                image::PdfImageCompression::Auto,
                max_pixels,
            )
            // The packed bytes stay in memory next to the unpacked ones.
            .saturating_add(data.len() as u64),
        )
    }
}

fn sendable(error: Box<dyn std::error::Error>) -> NativeError {
    let NativeErrorEnvelope { code, message } = NativeErrorEnvelope::from_error(error.as_ref());
    NativeError::new(code, message)
}

/// The page directories of the TIFFs, reported before any page is read, so a host can say how long
/// a book is from the start. A damaged file is left to its own turn, which names what is wrong.
pub fn report_tiff_pages(host: &impl Host, names: &[String]) -> Result<()> {
    let total = names.len() as u32;
    let mut any = false;
    for (index, name) in names.iter().enumerate() {
        if !name_has_extension(name, &["tif", "tiff"]) {
            continue;
        }
        let frames = tiff_io::verify_tiff_ifd_chain(
            &mut Input::open(host, index)?,
            name,
            tiff_io::DEFAULT_MAX_TIFF_FRAMES,
        );
        if let Ok(frames @ 1..) = frames {
            any = true;
            host.progress_input(
                0,
                total,
                "reading-pages",
                InputProgress {
                    input: index as u32,
                    page: None,
                    pages: Some(frames as u32),
                },
            )?;
        }
    }
    if any {
        host.progress_input(0, total, "pages", InputProgress::default())?;
    }
    Ok(())
}

/// Consume inputs in order, keeping huge multi-page TIFFs seekable while
/// decoding/encoding bounded images in decoded-size-bounded parallel batches. A failure waits for
/// its turn like a finished input, so the count reported last is the input that failed.
pub fn write_images(
    host: &impl Host,
    output: impl Write,
    names: &[String],
    first: usize,
    total: usize,
    width: Option<f64>,
) -> Result<usize> {
    let width = validate_image_page_width_points(width)?;
    let (max_pixels, max_input_bytes) = combine_limits(host);
    let budget_bytes = decoded_batch_budget(host.memory_mb());
    let read = |index: usize, name| -> Result<BatchStep<_, (usize, Result<_>)>> {
        let is_tiff = name_has_extension(name, &["tif", "tiff"]);
        let len = host.input_len(index)?;
        // A lone TIFF has no other file to share the workers with, and its pages can be
        // reported one by one when it streams.
        if is_tiff
            && (cfg!(target_family = "wasm") || names.len() == 1 || len > MAX_PARALLEL_TIFF_BYTES)
        {
            return Ok(BatchStep::Ready((index, Ok(name))));
        }
        if len > max_input_bytes {
            return Err(too_large_error(format!(
                "Image is too large to combine: {name}"
            )));
        }
        let data = host.input(index)?;
        let Some(weight) = decoded_image_weight(name, &data, max_pixels, budget_bytes) else {
            return Ok(BatchStep::Ready((index, Ok(name))));
        };
        Ok(BatchStep::Work {
            input: (index, name, data),
            weight,
        })
    };
    let mut count = 0;
    let mut writer = pdf::write_pdf_to_writer(output, None, width, |pdf| {
        run_ordered_batch(
            names.iter().enumerate(),
            host.workers(),
            budget_bytes,
            |(offset, name)| {
                let index = first + offset;
                Ok(read(index, name.as_str())
                    .unwrap_or_else(|error| BatchStep::Ready((index, Err(error)))))
            },
            |(index, name, data), _| {
                let res = (|| -> Result<Vec<(pdf::ImagePage, u16)>> {
                    if name_has_extension(name, &["jpeg", "jpg"]) {
                        let (page, rotation) =
                            image::read_oriented_jpeg_page(data, max_pixels, None, name)?;
                        Ok(vec![(page, rotation)])
                    } else if name_has_extension(name, &["png"]) {
                        let (page, rotation) =
                            image::read_oriented_png_page(&data, max_pixels, None)?;
                        Ok(vec![(page, rotation)])
                    } else if name_has_extension(name, &["webp"]) {
                        let (page, rotation) = image::read_oriented_decoded_raster_page(
                            "webp", &data, max_pixels, None,
                        )?;
                        Ok(vec![(page, rotation)])
                    } else if name_has_extension(name, &["tif", "tiff"]) {
                        let mut pages = Vec::new();
                        tiff_io::visit_tiff_pdf_pages_from_reader(
                            std::io::Cursor::new(data),
                            name,
                            max_pixels,
                            None,
                            tiff_io::DEFAULT_MAX_TIFF_FRAMES,
                            None,
                            |page| {
                                pages.push((page, 0));
                                Ok(())
                            },
                        )?;
                        Ok(pages)
                    } else {
                        let mut pages = Vec::new();
                        image::visit_image_pages_from_loaded_file_bytes(
                            Path::new(name),
                            data,
                            max_pixels,
                            None,
                            tiff_io::DEFAULT_MAX_TIFF_FRAMES,
                            None,
                            |page| {
                                pages.push((page, 0));
                                Ok(())
                            },
                        )?;
                        Ok(pages)
                    }
                })();
                Ok::<_, NativeError>((index, res.map_err(sendable)))
            },
            |out| {
                match out {
                    BatchOutput::Ready((index, name)) => {
                        let name = name?;
                        let mut page_number = 0;
                        tiff_io::visit_tiff_pdf_pages_from_reader(
                            Input::open(host, index)?,
                            name,
                            max_pixels,
                            None,
                            tiff_io::DEFAULT_MAX_TIFF_FRAMES,
                            None,
                            |page| {
                                pdf.add_image_page(&page, None, None, 0)?;
                                count += 1;
                                page_number += 1;
                                host.progress_input(
                                    index as u32,
                                    total as u32,
                                    "pages",
                                    InputProgress {
                                        input: index as u32,
                                        page: Some(page_number),
                                        pages: None,
                                    },
                                )?;
                                Ok(())
                            },
                        )?;
                        host.progress((index + 1) as u32, total as u32)?;
                    }
                    BatchOutput::Worked((index, pages)) => {
                        for (page, rotation) in pages? {
                            pdf.add_image_page(&page, None, None, rotation)?;
                            count += 1;
                        }
                        host.progress((index + 1) as u32, total as u32)?;
                    }
                }
                Ok(())
            },
        )
    })?;
    writer.flush()?;
    Ok(count)
}

#[cfg(all(test, not(any(target_family = "wasm", target_os = "android"))))]
#[test]
fn desktop_combine_admits_96mp_image_within_memory_budget() {
    use std::io;

    struct BudgetHost {
        image: Vec<u8>,
        memory_mb: Option<usize>,
    }

    impl Host for BudgetHost {
        fn input_len(&self, index: usize) -> io::Result<u64> {
            (index == 0)
                .then_some(self.image.len() as u64)
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }
        fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            if index != 0 {
                return Err(io::ErrorKind::NotFound.into());
            }
            let start = offset as usize;
            let end = start
                .checked_add(buffer.len())
                .filter(|&e| e <= self.image.len())
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            buffer.copy_from_slice(&self.image[start..end]);
            Ok(())
        }
        fn create(&self, _name: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(io::sink()))
        }
        fn scratch(&self, _name: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn scratch_len(&self, _name: &str) -> io::Result<Option<u64>> {
            Ok(None)
        }
        fn read_scratch_at(&self, _name: &str, _offset: u64, _buffer: &mut [u8]) -> io::Result<()> {
            Err(io::ErrorKind::NotFound.into())
        }
        fn rename(&self, _from: &str, _to: &str) -> io::Result<()> {
            Ok(())
        }
        fn remove(&self, _name: &str) -> io::Result<()> {
            Ok(())
        }
        fn progress(&self, _completed: u32, _total: u32) -> io::Result<()> {
            Ok(())
        }
        fn workers(&self) -> usize {
            1
        }
        fn memory_mb(&self) -> Option<usize> {
            self.memory_mb
        }
    }

    // 12,000 x 8,000 = 96 MP exceeds the legacy 80 MP fixed ceiling.
    let (w, h) = (12_000u16, 8_000u16);
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 50)
        .encode(
            &vec![128u8; usize::from(w) * usize::from(h)],
            w,
            h,
            jpeg_encoder::ColorType::Luma,
        )
        .unwrap();

    // Small memory budget (512 MiB) stays clamped at the 80 MP floor and refuses 96 MP.
    let small_host = BudgetHost {
        image: jpeg.clone(),
        memory_mb: Some(512),
    };
    assert_eq!(combine_limits(&small_host).0, DEFAULT_MAX_IMAGE_PIXELS);
    let mut out = Vec::new();
    assert!(write_images(&small_host, &mut out, &["big.jpg".into()], 0, 1, None).is_err());

    // Desktop 2 GiB budget scales the ceiling to 128 MP and admits the 96 MP image.
    let desktop_host = BudgetHost {
        image: jpeg,
        memory_mb: Some(2048),
    };
    assert!(combine_limits(&desktop_host).0 >= 96_000_000);
    let mut out = Vec::new();
    let pages = write_images(&desktop_host, &mut out, &["big.jpg".into()], 0, 1, None).unwrap();
    assert_eq!(pages, 1);
    assert!(out.starts_with(b"%PDF-"));
}
