use crate::{
    image, name_has_extension, pdf, tiff_io, too_large_error, validate_image_page_width_points,
    Result, DEFAULT_MAX_IMAGE_PIXELS,
};
use evb_native_support::job::{Host, Input};
use std::{io::Write, path::Path};

#[cfg(not(target_family = "wasm"))]
const MAX_PARALLEL_BATCH_BYTES: u64 = 64 * 1024 * 1024;
#[cfg(not(target_family = "wasm"))]
const MAX_PARALLEL_BATCH_ITEMS: usize = 8;

#[cfg(not(target_family = "wasm"))]
type PreparedBatchItem = std::result::Result<
    (usize, Vec<(pdf::ImagePage, u16)>),
    (Option<evb_native_support::NativeErrorCode>, String),
>;

/// Consume one input at a time, keeping TIFFs seekable even in a browser.
pub fn write_images(
    host: &impl Host,
    output: impl Write,
    names: &[String],
    first: usize,
    total: usize,
    width: Option<f64>,
) -> Result<usize> {
    let width = validate_image_page_width_points(width)?;
    let mut count = 0;
    let mut writer = pdf::write_pdf_to_writer(output, None, width, |pdf| {
        #[cfg(not(target_family = "wasm"))]
        {
            let batch_limit = host.workers().clamp(1, MAX_PARALLEL_BATCH_ITEMS);
            if batch_limit > 1 && names.len() > 1 {
                use rayon::prelude::*;
                let mut offset = 0usize;
                let mut pending = None;
                while offset < names.len() {
                    if name_has_extension(&names[offset], &["tif", "tiff"]) {
                        let index = first + offset;
                        tiff_io::visit_tiff_pdf_pages_from_reader(
                            Input::open(host, index)?,
                            &names[offset],
                            DEFAULT_MAX_IMAGE_PIXELS,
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

                    // Stage a bounded batch of consecutive non-TIFF inputs on
                    // the calling thread, decode/encode them in parallel, then
                    // write pages and report progress in exact input order.
                    let mut batch: Vec<(usize, &str, Vec<u8>)> = Vec::with_capacity(batch_limit);
                    let mut batch_bytes = 0u64;
                    let mut deferred_load_err: Option<Box<dyn std::error::Error>> = None;
                    while offset < names.len() && batch.len() < batch_limit {
                        let name = &names[offset];
                        if name_has_extension(name, &["tif", "tiff"]) {
                            break;
                        }
                        let index = first + offset;
                        let len = match host.input_len(index) {
                            Ok(len) => len,
                            Err(err) => {
                                deferred_load_err = Some(err.into());
                                break;
                            }
                        };
                        if len > 512 * 1024 * 1024 {
                            deferred_load_err = Some(too_large_error(format!(
                                "Image is too large to combine: {name}"
                            )));
                            break;
                        }
                        if !batch.is_empty()
                            && batch_bytes.saturating_add(len) > MAX_PARALLEL_BATCH_BYTES
                        {
                            break;
                        }
                        let (data, charge) = if let Some(next) = pending.take() {
                            next
                        } else {
                            let data = match host.input(index) {
                                Ok(data) => data,
                                Err(err) => {
                                    deferred_load_err = Some(err.into());
                                    break;
                                }
                            };
                            let working = if name_has_extension(name, &["png"]) {
                                image::estimate_image_bytes_decode_bytes(
                                    "png",
                                    &data,
                                    image::PdfImageCompression::Auto,
                                    DEFAULT_MAX_IMAGE_PIXELS,
                                )
                            } else {
                                0
                            };
                            let charge = (data.len() as u64).saturating_add(working);
                            (data, charge)
                        };
                        if !batch.is_empty()
                            && batch_bytes.saturating_add(charge) > MAX_PARALLEL_BATCH_BYTES
                        {
                            pending = Some((data, charge));
                            break;
                        }
                        batch_bytes = batch_bytes.saturating_add(charge);
                        batch.push((index, name.as_str(), data));
                        offset += 1;
                    }

                    let prepared: Vec<PreparedBatchItem> = batch
                        .into_par_iter()
                        .map(|(index, name, data)| {
                            let res = (|| -> Result<Vec<(pdf::ImagePage, u16)>> {
                                if name_has_extension(name, &["jpeg", "jpg"]) {
                                    let (page, rotation) = image::read_oriented_jpeg_page(
                                        data,
                                        DEFAULT_MAX_IMAGE_PIXELS,
                                        None,
                                        name,
                                    )?;
                                    Ok(vec![(page, rotation)])
                                } else {
                                    let mut pages = Vec::new();
                                    image::visit_image_pages_from_loaded_file_bytes(
                                        Path::new(name),
                                        data,
                                        DEFAULT_MAX_IMAGE_PIXELS,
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
                    DEFAULT_MAX_IMAGE_PIXELS,
                    None,
                    tiff_io::DEFAULT_MAX_TIFF_FRAMES,
                    None,
                    |page| emit(page, 0),
                )?;
            } else {
                if host.input_len(index)? > 512 * 1024 * 1024 {
                    return Err(too_large_error(format!(
                        "Image is too large to combine: {name}"
                    )));
                }
                let data = host.input(index)?;
                if name_has_extension(name, &["jpeg", "jpg"]) {
                    let (page, rotation) =
                        image::read_oriented_jpeg_page(data, DEFAULT_MAX_IMAGE_PIXELS, None, name)?;
                    emit(page, rotation)?;
                } else {
                    image::visit_image_pages_from_loaded_file_bytes(
                        Path::new(name),
                        data,
                        DEFAULT_MAX_IMAGE_PIXELS,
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
