use crate::{
    file_extension, image, jpx::SIGNATURE_BOX, name_has_extension, pdf, tiff_io, too_large_error,
    validate_image_page_width_points, Result, DEFAULT_MAX_IMAGE_PIXELS,
};
use evb_native_support::{
    batch::{decoded_batch_budget, run_ordered_stream, BatchOutput, BatchStep},
    job::{Host, Input, InputProgress},
    NativeError, NativeErrorEnvelope,
};
use std::{
    borrow::Cow,
    io::{self, Read, Write},
    sync::atomic::Ordering,
};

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
            return tiff_io::probe_tiff_weight(data, budget_bytes);
        }
        Some(
            image::estimate_image_bytes_decode_bytes(
                file_extension(name),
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

/// The directories of a TIFF. Of any other picture only the signature its decoder asks for is read.
pub fn count_pages(host: &impl Host, name: &str) -> Result<usize> {
    let mut input = Input::open(host, 0)?;
    let signature: &[u8] = match file_extension(name).to_ascii_lowercase().as_str() {
        "tif" | "tiff" => return tiff_io::count_tiff_pages(input),
        "png" => b"\x89PNG\r\n\x1a\n",
        "jpg" | "jpeg" => b"\xff\xd8",
        "gif" => b"GIF8",
        "bmp" => b"BM",
        "webp" => b"RIFF",
        "jp2" => SIGNATURE_BOX,
        "pgm" | "ppm" => b"P",
        _ => return Err(format!("Unsupported image extension: {name}").into()),
    };
    let mut head = vec![0; signature.len()];
    input.read_exact(&mut head)?;
    if head != signature {
        return Err("The picture has no readable header".into());
    }
    Ok(1)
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
    let cancel = host.cancel_flag();
    let mut writer = pdf::write_pdf_to_writer(output, None, width, |pdf| {
        run_ordered_stream(
            names.iter().enumerate(),
            || host.workers(),
            budget_bytes,
            cancel.as_deref(),
            |(offset, name)| {
                if cancel
                    .as_deref()
                    .is_some_and(|flag| flag.load(Ordering::Relaxed))
                {
                    return Err(io::Error::from(io::ErrorKind::Interrupted).into());
                }
                let index = first + offset;
                Ok(read(index, name.as_str())
                    .unwrap_or_else(|error| BatchStep::Ready((index, Err(error)))))
            },
            |(index, name, data), _| {
                let res = (|| -> Result<Vec<(pdf::ImagePage, u16)>> {
                    let mut pages = Vec::new();
                    image::visit_image_pages_from_source_bytes(
                        name,
                        Cow::Owned(data),
                        max_pixels,
                        None,
                        tiff_io::DEFAULT_MAX_TIFF_FRAMES,
                        None,
                        |page, rotation| {
                            pages.push((page, rotation));
                            Ok(())
                        },
                    )?;
                    Ok(pages)
                })();
                Ok::<_, NativeError>((index, res.map_err(sendable)))
            },
            |(_, res)| match res {
                #[cfg(not(target_family = "wasm"))]
                Ok(pages) => pages.iter().map(|(page, _)| page.payload_bytes()).sum(),
                #[cfg(target_family = "wasm")]
                Ok(_) => 0,
                Err(_) => 0,
            },
            |out| {
                match out {
                    BatchOutput::Ready((index, name)) => {
                        let name = name?;
                        let mut page_number = 0;
                        let workers = host.workers();
                        let source = (workers > 1 && names.len() == 1)
                            .then(|| host.input_file(index))
                            .flatten();
                        let pool = source.and_then(|file| {
                            scan_primitives::parallel::ThreadPoolBuilder::new()
                                .num_threads(workers)
                                .build()
                                .ok()
                                .map(|pool| (file, pool))
                        });
                        tiff_io::visit_tiff_pdf_pages_from_reader(
                            Input::open(host, index)?,
                            pool.as_ref(),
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

#[cfg(all(test, not(any(target_family = "wasm", target_os = "android"))))]
#[test]
fn combine_enforces_live_memory_input_ceiling_before_reading_file() {
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct OversizedHost {
        reported_len: u64,
        memory_mb: Option<usize>,
        read_called: AtomicBool,
    }

    impl Host for OversizedHost {
        fn input_len(&self, index: usize) -> io::Result<u64> {
            (index == 0)
                .then_some(self.reported_len)
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }
        fn read_at(&self, _index: usize, _offset: u64, _buffer: &mut [u8]) -> io::Result<()> {
            self.read_called.store(true, Ordering::SeqCst);
            Err(io::Error::other("must not read oversized input"))
        }
        fn create(&self, _name: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(io::sink()))
        }
        fn scratch(&self, _name: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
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
            4
        }
        fn memory_mb(&self) -> Option<usize> {
            self.memory_mb
        }
    }

    // On a 4 GiB PC with 200 MiB free, live memory_mb stays 200 MiB (512 MiB
    // input ceiling) even if maxWorkers is 4; a 700 MiB non-TIFF image must be
    // rejected before `host.input` reads any bytes into memory.
    let host = OversizedHost {
        reported_len: 700 * 1024 * 1024,
        memory_mb: Some(200),
        read_called: AtomicBool::new(false),
    };
    let (max_pixels, max_input_bytes) = combine_limits(&host);
    assert_eq!(max_pixels, DEFAULT_MAX_IMAGE_PIXELS);
    assert_eq!(max_input_bytes, 512 * 1024 * 1024);
    assert_eq!(decoded_batch_budget(host.memory_mb()), 64 * 1024 * 1024);

    let mut out = Vec::new();
    let err = write_images(&host, &mut out, &["huge.jpg".into()], 0, 1, None).unwrap_err();
    assert!(
        err.to_string().contains("too large"),
        "expected too-large rejection, got {err}"
    );
    assert!(
        !host.read_called.load(Ordering::SeqCst),
        "oversized input must be refused before reading file bytes"
    );
}

#[cfg(all(test, not(any(target_family = "wasm", target_os = "android"))))]
#[test]
fn combine_polls_live_workers_in_admission_loop_and_drains_in_order() {
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct DynamicWorkersHost {
        images: Vec<Vec<u8>>,
        live_workers: AtomicUsize,
        worker_polls: AtomicUsize,
    }

    impl Host for DynamicWorkersHost {
        fn input_len(&self, index: usize) -> io::Result<u64> {
            self.images
                .get(index)
                .map(|img| img.len() as u64)
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }
        fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            let img = self
                .images
                .get(index)
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            let start = offset as usize;
            let end = start
                .checked_add(buffer.len())
                .filter(|&e| e <= img.len())
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            buffer.copy_from_slice(&img[start..end]);
            Ok(())
        }
        fn create(&self, _name: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(io::sink()))
        }
        fn scratch(&self, _name: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn rename(&self, _from: &str, _to: &str) -> io::Result<()> {
            Ok(())
        }
        fn remove(&self, _name: &str) -> io::Result<()> {
            Ok(())
        }
        fn progress(&self, completed: u32, _total: u32) -> io::Result<()> {
            // Simulate memory recovering after page 1, then dipping again after page 5.
            match completed {
                1 => self.live_workers.store(3, Ordering::SeqCst),
                5 => self.live_workers.store(1, Ordering::SeqCst),
                _ => {}
            }
            Ok(())
        }
        fn workers(&self) -> usize {
            self.worker_polls.fetch_add(1, Ordering::SeqCst);
            self.live_workers.load(Ordering::SeqCst)
        }
        fn memory_mb(&self) -> Option<usize> {
            Some(512)
        }
    }

    let count = 10usize;
    let mut images = Vec::with_capacity(count);
    let mut names = Vec::with_capacity(count);
    for i in 0..count {
        let w = (100 + i * 10) as u16;
        let h = 80u16;
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 60)
            .encode(
                &vec![(i * 20) as u8; usize::from(w) * usize::from(h)],
                w,
                h,
                jpeg_encoder::ColorType::Luma,
            )
            .unwrap();
        images.push(jpeg);
        names.push(format!("page-{i:02}.jpg"));
    }

    let host = DynamicWorkersHost {
        images,
        live_workers: AtomicUsize::new(1),
        worker_polls: AtomicUsize::new(0),
    };
    let mut out = Vec::new();
    let written = write_images(&host, &mut out, &names, 0, count, None).unwrap();
    assert_eq!(written, count);
    assert!(out.starts_with(b"%PDF-"));
    assert!(
        host.worker_polls.load(Ordering::SeqCst) >= count,
        "Combine must poll host.workers() in its admission loop (got {} polls for {count} images)",
        host.worker_polls.load(Ordering::SeqCst)
    );
    // Verify every page MediaBox is written in exact input order across 1 -> 3 -> 1 transitions.
    let pdf_text = String::from_utf8_lossy(&out);
    let media_boxes: Vec<String> = pdf_text
        .match_indices("/MediaBox [0 0 ")
        .map(|(start, _)| {
            let rest = &pdf_text[start..];
            let end = rest.find(']').unwrap();
            rest[..=end].to_owned()
        })
        .collect();
    let expected: Vec<String> = (0..count)
        .map(|i| format!("/MediaBox [0 0 {:.4} 80.0000]", (100 + i * 10) as f64))
        .collect();
    assert_eq!(media_boxes, expected);
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn combine_checks_cancel_before_reading_next_input() {
    use std::io::{self, Write};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };

    struct CancelBeforeSecondReadHost {
        images: Vec<Vec<u8>>,
        cancel: Arc<AtomicBool>,
        reads: AtomicUsize,
    }

    impl Host for CancelBeforeSecondReadHost {
        fn input(&self, index: usize) -> io::Result<Vec<u8>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(self.images[index].clone())
        }
        fn input_len(&self, index: usize) -> io::Result<u64> {
            Ok(self.images[index].len() as u64)
        }
        fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let src = &self.images[index];
            let start = offset as usize;
            let end = start + buffer.len();
            buffer.copy_from_slice(&src[start..end]);
            Ok(())
        }
        fn create(&self, _name: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(io::sink()))
        }
        fn scratch(&self, _name: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn rename(&self, _from: &str, _to: &str) -> io::Result<()> {
            Ok(())
        }
        fn remove(&self, _name: &str) -> io::Result<()> {
            Ok(())
        }
        fn progress(&self, _completed: u32, _total: u32) -> io::Result<()> {
            self.cancel.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
            Some(Arc::clone(&self.cancel))
        }
        fn workers(&self) -> usize {
            1
        }
        fn memory_mb(&self) -> Option<usize> {
            Some(512)
        }
    }

    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 60)
        .encode(&vec![128u8; 64 * 64], 64, 64, jpeg_encoder::ColorType::Luma)
        .unwrap();
    let host = CancelBeforeSecondReadHost {
        images: vec![jpeg.clone(), jpeg.clone(), jpeg],
        cancel: Arc::new(AtomicBool::new(false)),
        reads: AtomicUsize::new(0),
    };
    let names = vec!["a.jpg".to_owned(), "b.jpg".to_owned(), "c.jpg".to_owned()];
    let mut out = Vec::new();
    let err = write_images(&host, &mut out, &names, 0, names.len(), None)
        .expect_err("cancelled combine must abort before reading the next input");
    assert!(
        err.to_string().to_lowercase().contains("interrupt")
            || err.to_string().to_lowercase().contains("cancel"),
        "expected cancellation error, got: {err}"
    );
    assert_eq!(
        host.reads.load(Ordering::SeqCst),
        1,
        "Combine must not read the second input after cancel was requested"
    );
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn extension_rules_agree_on_dotless_leading_dot_and_directory_dots() {
    struct SliceHost<'a>(&'a [u8]);
    impl Host for SliceHost<'_> {
        fn input_len(&self, _: usize) -> io::Result<u64> {
            Ok(self.0.len() as u64)
        }
        fn read_at(&self, _: usize, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            let start = offset as usize;
            let end = start
                .checked_add(buf.len())
                .filter(|&e| e <= self.0.len())
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            buf.copy_from_slice(&self.0[start..end]);
            Ok(())
        }
        fn create(&self, _: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(io::sink()))
        }
        fn scratch(&self, _: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn rename(&self, _: &str, _: &str) -> io::Result<()> {
            Ok(())
        }
        fn remove(&self, _: &str) -> io::Result<()> {
            Ok(())
        }
        fn progress(&self, _: u32, _: u32) -> io::Result<()> {
            Ok(())
        }
        fn workers(&self) -> usize {
            1
        }
    }

    let png = evb_raster_io::encode_png(evb_raster_io::PixelBuffer::Gray {
        width: 8,
        height: 8,
        stride: 8,
        data: &[128; 64],
    })
    .unwrap();
    assert!(count_pages(&SliceHost(b"\xff\xd8\xff\xd9"), "jpg").is_err());
    assert!(count_pages(&SliceHost(b"\xff\xd8\xff\xd9"), "dir.jpg/noext").is_err());
    assert_eq!(count_pages(&SliceHost(&png), ".png").unwrap(), 1);
    assert_eq!(
        decoded_image_weight(".png", &png, DEFAULT_MAX_IMAGE_PIXELS, u64::MAX),
        decoded_image_weight("a.png", &png, DEFAULT_MAX_IMAGE_PIXELS, u64::MAX)
    );
}
