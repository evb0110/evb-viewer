use crate::{
    image, name_has_extension, pdf, tiff_io, too_large_error, validate_image_page_width_points,
    Result, DEFAULT_MAX_IMAGE_PIXELS,
};
use evb_native_support::job::{Host, Input};
use std::{io::Write, path::Path};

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
                    250,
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
                        image::read_oriented_jpeg_page(data, DEFAULT_MAX_IMAGE_PIXELS, None)?;
                    emit(page, rotation)?;
                } else {
                    image::visit_image_pages_from_loaded_file_bytes(
                        Path::new(name),
                        data,
                        DEFAULT_MAX_IMAGE_PIXELS,
                        None,
                        250,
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
