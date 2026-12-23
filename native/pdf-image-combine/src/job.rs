use crate::{
    image, name_has_extension, pdf, tiff_io, too_large_error, validate_image_page_width_points,
    Result, DEFAULT_MAX_IMAGE_PIXELS,
};
use evb_native_support::job::{Host, Input};
use std::{io::Write, path::Path};

#[cfg(not(target_family = "wasm"))]
const MAX_PARALLEL_BATCH_BYTES: usize = 64 * 1024 * 1024;
#[cfg(not(target_family = "wasm"))]
const MAX_PARALLEL_BATCH_ITEMS: usize = 8;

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

#[cfg(not(target_family = "wasm"))]
type PreparedBatchItem = std::result::Result<
    (usize, Vec<(pdf::ImagePage, u16)>),
    (Option<evb_native_support::NativeErrorCode>, String),
>;

/// Consume one input at a time, keeping large multi-page TIFFs seekable even in a browser.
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
    let mut count = 0;
    let mut writer = pdf::write_pdf_to_writer(output, None, width, |pdf| {
        #[cfg(not(target_family = "wasm"))]
        {
            let batch_limit = host.workers().clamp(1, MAX_PARALLEL_BATCH_ITEMS);
            if batch_limit > 1 && names.len() > 1 {
                use rayon::prelude::*;
                let mut offset = 0usize;
                while offset < names.len() {
                    let is_streaming_tiff = name_has_extension(&names[offset], &["tif", "tiff"])
                        && host
                            .input_len(first + offset)
                            .is_ok_and(|len| len > MAX_PARALLEL_BATCH_BYTES as u64);
                    if is_streaming_tiff {
                        let index = first + offset;
                        tiff_io::visit_tiff_pdf_pages_from_reader(
                            Input::open(host, index)?,
                            &names[offset],
                            max_pixels,
                            None,
                            tiff_io::DEFAULT_MAX_TIFF_FRAMES,
                            None,
                            |page| {
                                pdf.add_image_page(&page, None, None, 0)?;
                                count += 1;
                                Ok(())
                            },
                        )?;
                        host.progress((index + 1) as u32, total as u32)?;
                        offset += 1;
                        continue;
                    }

                    // Stage a bounded batch of consecutive inputs (including
                    // bounded TIFFs) on the calling thread, decode/encode them
                    // in parallel, then write pages and report progress in exact
                    // input order.
                    let mut batch: Vec<(usize, &str, Vec<u8>)> = Vec::with_capacity(batch_limit);
                    let mut batch_bytes = 0usize;
                    let mut deferred_load_err: Option<Box<dyn std::error::Error>> = None;
                    while offset < names.len() && batch.len() < batch_limit {
                        let name = &names[offset];
                        let index = first + offset;
                        let len = match host.input_len(index) {
                            Ok(len) => len,
                            Err(err) => {
                                deferred_load_err = Some(err.into());
                                break;
                            }
                        };
                        if name_has_extension(name, &["tif", "tiff"])
                            && len > MAX_PARALLEL_BATCH_BYTES as u64
                        {
                            break;
                        }
                        if len > max_input_bytes {
                            deferred_load_err = Some(too_large_error(format!(
                                "Image is too large to combine: {name}"
                            )));
                            break;
                        }
                        let len_usize = len as usize;
                        if !batch.is_empty()
                            && batch_bytes.saturating_add(len_usize) > MAX_PARALLEL_BATCH_BYTES
                        {
                            break;
                        }
                        let data = match host.input(index) {
                            Ok(data) => data,
                            Err(err) => {
                                deferred_load_err = Some(err.into());
                                break;
                            }
                        };
                        batch_bytes = batch_bytes.saturating_add(data.len());
                        batch.push((index, name.as_str(), data));
                        offset += 1;
                    }

                    let prepared: Vec<PreparedBatchItem> = batch
                        .into_par_iter()
                        .map(|(index, name, data)| {
                            let res = (|| -> Result<Vec<(pdf::ImagePage, u16)>> {
                                if name_has_extension(name, &["jpeg", "jpg"]) {
                                    let (page, rotation) = image::read_oriented_jpeg_page(
                                        data, max_pixels, None, name,
                                    )?;
                                    Ok(vec![(page, rotation)])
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
                            res.map(|pages| (index, pages)).map_err(|err| {
                                let code = err
                                    .downcast_ref::<evb_native_support::NativeError>()
                                    .map(|e| e.code);
                                (code, err.to_string())
                            })
                        })
                        .collect();

                    for item in prepared {
                        match item {
                            Ok((index, pages)) => {
                                for (page, rotation) in pages {
                                    pdf.add_image_page(&page, None, None, rotation)?;
                                    count += 1;
                                }
                                host.progress((index + 1) as u32, total as u32)?;
                            }
                            Err((Some(code), msg)) => {
                                return Err(Box::new(evb_native_support::NativeError::new(
                                    code, msg,
                                )));
                            }
                            Err((None, msg)) => return Err(msg.into()),
                        }
                    }

                    if let Some(err) = deferred_load_err {
                        return Err(err);
                    }
                }
                return Ok(());
            }
        }

        for (offset, name) in names.iter().enumerate() {
            let index = first + offset;
            let mut emit = |page, rotation| {
                pdf.add_image_page(&page, None, None, rotation)?;
                count += 1;
                Ok(())
            };
            if name_has_extension(name, &["tif", "tiff"]) {
                tiff_io::visit_tiff_pdf_pages_from_reader(
                    Input::open(host, index)?,
                    name,
                    max_pixels,
                    None,
                    tiff_io::DEFAULT_MAX_TIFF_FRAMES,
                    None,
                    |page| emit(page, 0),
                )?;
            } else {
                if host.input_len(index)? > max_input_bytes {
                    return Err(too_large_error(format!(
                        "Image is too large to combine: {name}"
                    )));
                }
                let data = host.input(index)?;
                if name_has_extension(name, &["jpeg", "jpg"]) {
                    let (page, rotation) =
                        image::read_oriented_jpeg_page(data, max_pixels, None, name)?;
                    emit(page, rotation)?;
                } else {
                    image::visit_image_pages_from_loaded_file_bytes(
                        Path::new(name),
                        data,
                        max_pixels,
                        None,
                        tiff_io::DEFAULT_MAX_TIFF_FRAMES,
                        None,
                        |page| emit(page, 0),
                    )?;
                }
            }
            host.progress((index + 1) as u32, total as u32)?;
        }
        Ok(())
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
