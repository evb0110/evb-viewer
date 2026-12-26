//! A single stream holds either a ZIP or consecutive complete images. The host
//! publishes ranges only after the entire job succeeds.
mod pdf;
mod tiff;

use crate::Result;
use evb_native_support::{
    batch::{decoded_batch_budget, run_ordered_batch, BatchOutput, BatchStep},
    job::Host,
    NativeError, NativeErrorEnvelope,
};
use jpeg_encoder::{ColorType, Encoder, PixelDensity, PixelDensityUnit};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, io::Write};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
enum ExportSource {
    Pdf,
    Djvu,
    Rgba(Vec<RasterSize>),
}

#[derive(Deserialize, Serialize, Clone, Copy)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RasterSize {
    pub width: u32,
    pub height: u32,
    pub dpi_x: u32,
    pub dpi_y: u32,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
enum ExportFormat {
    Jpeg,
    Png,
    Tiff,
    MultipageTiff,
    Zip,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportOptions {
    source: ExportSource,
    format: ExportFormat,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    page_numbers: Option<Vec<u32>>,
    #[serde(default)]
    desktop: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    print: Option<bool>,
    /// The resolution wanted for a print job. The pixel limits may lower it.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    print_dpi: Option<u32>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    max_part_bytes: Option<u32>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    components: Option<Vec<String>>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExportPageSize {
    pub width_pts: f64,
    pub height_pts: f64,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ExportFile {
    suffix: String,
    offset: u64,
    length: u64,
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExportDpiLimit {
    pub requested_dpi: u32,
    pub used_dpi: u32,
    pub page_count: u32,
}

#[derive(Serialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExportReport {
    files: Vec<ExportFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    page_sizes: Option<Vec<ExportPageSize>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    dpi_clamped: Option<ExportDpiLimit>,
    // Pages saved with 8 bits per color although a picture on them has more.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    eight_bit_pages: Option<Vec<u32>>,
}

impl ExportReport {
    fn add(&mut self, suffix: String, length: u64) {
        let offset = self.files.last().map_or(0, |f| f.offset + f.length);
        self.files.push(ExportFile {
            suffix,
            offset,
            length,
        });
    }
}

impl ExportOptions {
    pub(super) fn is_print(&self) -> bool {
        self.print.unwrap_or(false)
    }

    fn pages(&self, count: u32) -> Result<Vec<u32>> {
        let len = self.page_numbers.as_ref().map_or(count as usize, Vec::len);
        if len == 0 || len > 100_000 {
            return Err(format!("Image export needs 1 to 100000 pages, got {len}").into());
        }
        let mut pages = self
            .page_numbers
            .clone()
            .unwrap_or_else(|| (1..=count).collect());
        let mut seen = std::collections::HashSet::new();
        for &page in &pages {
            if page == 0 || page > count || !seen.insert(page) {
                return Err(format!(
                    "Invalid or duplicate image export page {page} (page count {count})"
                )
                .into());
            }
        }
        if self.desktop {
            pages.sort_unstable();
        }
        Ok(pages)
    }

    fn suffix(&self, index: usize, page: u32, count: usize) -> String {
        if count == 1 {
            String::new()
        } else if matches!(self.source, ExportSource::Djvu) {
            format!("-page-{page:03}")
        } else {
            format!("-{:03}", index + 1)
        }
    }
}

pub fn run(host: &impl Host, options: &ExportOptions, inputs: usize) -> Result<ExportReport> {
    if options.is_print()
        && (!matches!(options.source, ExportSource::Pdf)
            || !matches!(options.format, ExportFormat::Jpeg | ExportFormat::Png))
    {
        return Err("Print raster export supports PDF to JPEG or PNG only".into());
    }
    match &options.source {
        ExportSource::Pdf if inputs == 1 => pdf::export(host, options),
        ExportSource::Djvu => {
            use evb_djvu::{Document, Error, PixelFormat, RenderOptions};
            let names = options.components.as_deref().unwrap_or_default();
            if names.len() + 1 != inputs {
                return Err("Each DjVu component needs a source".into());
            }
            let mut document = Document::open(&host.input(0)?)?;
            let pages = options.pages(document.page_count.try_into()?)?;
            let render = RenderOptions {
                pixel_format: PixelFormat::Rgba,
                ..Default::default()
            };
            export_encoded_batched(
                host,
                options,
                &pages,
                host.workers(),
                |number| {
                    let page = document
                        .page(number as usize, |name| {
                            let i = names
                                .iter()
                                .position(|n| n == name)
                                .ok_or_else(|| Error::Missing(name.to_owned()))?;
                            Ok(host.input(i + 1)?)
                        })?
                        .clone();
                    let (w, h, _) = evb_djvu::dimensions(&page);
                    let weight = (w as u64).saturating_mul(h as u64).saturating_mul(4);
                    Ok((page, weight))
                },
                |_, page| {
                    let dpi = u32::from(page.dpi());
                    let image = evb_djvu::render(&page, &render)?.ok_or("Missing DjVu image")?;
                    let size = RasterSize {
                        width: image.width.try_into()?,
                        height: image.height.try_into()?,
                        dpi_x: dpi,
                        dpi_y: dpi,
                    };
                    if size.bytes()? != image.bytes.len() {
                        return Err("Unexpected decoded image length".into());
                    }
                    encode(options, size, image.bytes)
                },
            )
        }
        ExportSource::Rgba(sizes) if sizes.len() == inputs => {
            let pages = options.pages(inputs.try_into()?)?;
            export_encoded_batched(
                host,
                options,
                &pages,
                host.workers(),
                |page| {
                    let i = page as usize - 1;
                    let size = sizes[i];
                    let expected = size.bytes()? as u64;
                    if host.input_len(i)? != expected {
                        return Err("Unexpected RGBA image length".into());
                    }
                    Ok(((size, host.input(i)?), expected))
                },
                |_, (size, rgba)| {
                    if size.bytes()? != rgba.len() {
                        return Err("Unexpected decoded image length".into());
                    }
                    encode(options, size, rgba)
                },
            )
        }
        _ => Err("Image export source count mismatch".into()),
    }
}

impl RasterSize {
    fn bytes(self) -> Result<usize> {
        evb_image_codecs::assert_pixel_limit(
            self.width,
            self.height,
            evb_image_codecs::DEFAULT_MAX_IMAGE_PIXELS,
        )?;
        if self.dpi_x == 0 || self.dpi_y == 0 {
            return Err("Invalid image resolution".into());
        }
        Ok(self.width as usize * self.height as usize * 4)
    }
}

fn sendable(error: Box<dyn std::error::Error>) -> NativeError {
    let NativeErrorEnvelope { code, message } = NativeErrorEnvelope::from_error(error.as_ref());
    NativeError::new(code, message)
}

/// Prepares per-page inputs sequentially on the calling thread, renders and
/// encodes memory-bounded batches in parallel via `run_ordered_batch`, and
/// streams checkpoints + output bytes in exact page order.
pub(super) fn export_encoded_batched<T: Send>(
    host: &impl Host,
    options: &ExportOptions,
    pages: &[u32],
    max_workers: usize,
    mut prepare_page: impl FnMut(u32) -> Result<(T, u64)>,
    encode_page: impl Fn(u32, T) -> Result<Vec<u8>> + Sync,
) -> Result<ExportReport> {
    let total = pages.len() as u32
        * if options.format == ExportFormat::MultipageTiff {
            2
        } else {
            1
        };
    host.progress(0, total)?;
    let result = (|| -> Result<ExportReport> {
        let mut output = std::io::BufWriter::new(host.create("output")?);
        let mut report = ExportReport::default();
        let persist_checkpoints = !options.is_print();
        let budget_bytes = decoded_batch_budget(host.memory_mb());
        let cancel = host.cancel_flag();
        let cancelled = || {
            cancel
                .as_deref()
                .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
        };
        type WritePage<'a> = dyn FnMut(String, String, &[u8]) -> Result<()> + 'a;
        let mut visit = |write: &mut WritePage<'_>| -> Result<()> {
            run_ordered_batch(
                pages.iter().copied().enumerate(),
                max_workers,
                budget_bytes,
                |(index, page)| {
                    if cancelled() {
                        return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
                    }
                    let name = if !options.is_print()
                        && matches!(
                            options.format,
                            ExportFormat::Png | ExportFormat::Tiff | ExportFormat::MultipageTiff
                        ) {
                        format!("image-exact-v1-{page}")
                    } else {
                        format!("image-{page}")
                    };
                    let suffix = options.suffix(index, page, pages.len());
                    if let Some(bytes) = host.scratch(&name)? {
                        return Ok(BatchStep::Ready((index, name, suffix, bytes)));
                    }
                    let (prepared, weight) = prepare_page(page)?;
                    Ok(BatchStep::Work {
                        input: (index, page, name, suffix, prepared),
                        weight,
                    })
                },
                |(index, page, name, suffix, prepared), _| {
                    if cancelled() {
                        return Err(sendable(
                            std::io::Error::from(std::io::ErrorKind::Interrupted).into(),
                        ));
                    }
                    let bytes = encode_page(page, prepared).map_err(sendable)?;
                    Ok::<_, NativeError>((index, name, suffix, bytes))
                },
                |out| {
                    let (index, name, suffix, bytes, fresh) = match out {
                        BatchOutput::Ready((index, name, suffix, bytes)) => {
                            (index, name, suffix, bytes, false)
                        }
                        BatchOutput::Worked((index, name, suffix, bytes)) => {
                            (index, name, suffix, bytes, true)
                        }
                    };
                    if fresh && persist_checkpoints {
                        host.checkpoint(&name, &bytes)?;
                    }
                    write(name, suffix, &bytes)?;
                    host.progress(index as u32 + 1, total)?;
                    Ok(())
                },
            )
            .map_err(|error| {
                if cancelled() {
                    std::io::Error::from(std::io::ErrorKind::Interrupted).into()
                } else {
                    error
                }
            })
        };
        match options.format {
            ExportFormat::Zip => {
                let mut zip = ZipWriter::new_stream(&mut output);
                visit(&mut |_, suffix, bytes| {
                    zip.start_file(
                        format!("document-pages{suffix}.jpg"),
                        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
                    )?;
                    zip.write_all(bytes)?;
                    Ok(())
                })?;
                zip.finish()?;
            }
            ExportFormat::MultipageTiff => {
                let mut frames = Vec::with_capacity(pages.len());
                visit(&mut |name, _, bytes| {
                    frames.push(tiff::Frame::from_checkpoint(name, bytes)?);
                    Ok(())
                })?;
                tiff::combine(host, options, &frames, &mut output, &mut report)?;
            }
            _ => visit(&mut |_, suffix, bytes| {
                report.add(suffix, bytes.len() as u64);
                output.write_all(bytes)?;
                Ok(())
            })?,
        }
        output.flush()?;
        Ok(report)
    })();
    if result.is_err() {
        // Drop the writer before removing so Windows can unlink the partial file too.
        let _ = host.remove("output");
    }
    result
}

fn exact_png_output_bound(row_bytes: u64, height: u32) -> Option<u64> {
    if row_bytes == 0 || row_bytes > 1024 * 1024 || height == 0 {
        return None;
    }
    // One filter byte per row, zlib framing, default 4 KiB IDAT chunks.
    let filtered = row_bytes.checked_add(1)?.checked_mul(u64::from(height))?;
    let payload = filtered
        .checked_add(filtered.div_ceil(16384).checked_mul(5)?)?
        .checked_add(128)?;
    payload
        .checked_add(payload.div_ceil(4096).checked_mul(12)?)?
        .checked_add(1024)
}

fn exact_png_ppm(dpi: f64) -> Option<u32> {
    let value = (dpi / 0.0254).round();
    (20.0..=f64::from(u32::MAX))
        .contains(&value)
        .then_some(value as u32)
}

struct ExactPngOutput<'a> {
    bytes: &'a mut Vec<u8>,
    limit: usize,
}
impl Write for ExactPngOutput<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() > self.limit - self.bytes.len() {
            return Err(std::io::Error::other(
                "Exact PNG exceeds admitted output bound",
            ));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The samples of a scan from the top, `rows` rows at a time.
fn exact_scan_chunks<'a, 'b>(
    scan: &'a evb_pdf_page_ops::ExactScanRaster,
    mut source: Option<&'a mut evb_pdf_page_ops::ExactScanRows<'b>>,
    row_bytes: usize,
    rows: usize,
) -> impl Iterator<Item = Result<Cow<'a, [u8]>>> + use<'a, 'b> {
    let height = scan.height as usize;
    (0..height).step_by(rows).map(move |first| {
        let end = (first + rows).min(height);
        match &mut source {
            Some(source) => {
                let mut bytes = vec![0; (end - first) * row_bytes];
                source.read_rows(&mut bytes)?;
                Ok(Cow::Owned(bytes))
            }
            None => Ok(Cow::Borrowed(
                &scan.data[first * row_bytes..end * row_bytes],
            )),
        }
    })
}

/// Exact image export is a private path for a validated, physically upright
/// opaque scan from the source paint owner. No render DPI or RGBA conversion.
/// `rows` gives the samples of a scan too large to hold; `scan` then has no data.
/// `lanes` is how many TIFF strips may be packed at once, and in how much memory.
pub(super) fn encode_exact_scan(
    options: &ExportOptions,
    scan: &evb_pdf_page_ops::ExactScanRaster,
    rows: Option<&mut evb_pdf_page_ops::ExactScanRows<'_>>,
    lanes: (usize, u64),
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    if options.is_print() || !matches!(options.source, ExportSource::Pdf) {
        return Err("Exact scan encoding requires PDF picture export".into());
    }
    let (depth, color) = match (scan.bits_per_component, scan.components) {
        (1, 1) => (png::BitDepth::One, png::ColorType::Grayscale),
        (2, 1) => (png::BitDepth::Two, png::ColorType::Grayscale),
        (4, 1) => (png::BitDepth::Four, png::ColorType::Grayscale),
        (8, 1) => (png::BitDepth::Eight, png::ColorType::Grayscale),
        (16, 1) => (png::BitDepth::Sixteen, png::ColorType::Grayscale),
        (8, 3) => (png::BitDepth::Eight, png::ColorType::Rgb),
        (16, 3) => (png::BitDepth::Sixteen, png::ColorType::Rgb),
        _ => return Err("Unsupported exact scan sample layout".into()),
    };
    let row_bytes = usize::try_from(
        (u64::from(scan.width) * u64::from(scan.bits_per_component) * u64::from(scan.components))
            .div_ceil(8),
    )?;
    let pixels = u64::from(scan.width) * u64::from(scan.height);
    if row_bytes == 0
        || scan.height == 0
        || (rows.is_none() && row_bytes.checked_mul(scan.height as usize) != Some(scan.data.len()))
        || (scan.bits_per_component == 1
            && (pixels > 512_000_000 || scan.data.len() > 64 * 1024 * 1024))
    {
        return Err("Invalid exact scan dimensions or data".into());
    }
    cancel()?;
    match options.format {
        ExportFormat::Png => {
            let limit = usize::try_from(
                exact_png_output_bound(u64::try_from(row_bytes)?, scan.height)
                    .ok_or("Exact PNG output limits exceeded")?,
            )?;
            let mut output = Vec::new();
            output.try_reserve_exact(limit)?;
            let sink = ExactPngOutput {
                bytes: &mut output,
                limit,
            };
            let mut encoder = png::Encoder::new(sink, scan.width, scan.height);
            // A density PNG cannot hold is left out; the samples stay exact.
            encoder.set_pixel_dims(
                exact_png_ppm(scan.dpi_x)
                    .zip(exact_png_ppm(scan.dpi_y))
                    .map(|(xppu, yppu)| png::PixelDimensions {
                        xppu,
                        yppu,
                        unit: png::Unit::Meter,
                    }),
            );
            encoder.set_color(color);
            encoder.set_depth(depth);
            encoder.set_filter(png::Filter::Up);
            let mut writer = encoder.write_header()?;
            let mut stream = writer.stream_writer()?;
            // A row is the indivisible packed image unit; otherwise bound
            // cancellation work to chunks of at most 1 MiB.
            let chunk = (1024 * 1024 / row_bytes).max(1);
            for bytes in exact_scan_chunks(scan, rows, row_bytes, chunk) {
                cancel()?;
                stream.write_all(&bytes?)?;
            }
            stream.finish()?;
            writer.finish()?;
            cancel()?;
            Ok(output)
        }
        ExportFormat::Tiff | ExportFormat::MultipageTiff => tiff::encode_exact(
            scan,
            rows,
            row_bytes,
            options.format == ExportFormat::Tiff,
            lanes,
            cancel,
        ),
        _ => Err("Exact scan encoding requires PNG or TIFF".into()),
    }
}

fn encode(options: &ExportOptions, size: RasterSize, mut rgba: Vec<u8>) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    match options.format {
        ExportFormat::Png => {
            let mut encoder = png::Encoder::new(&mut bytes, size.width, size.height);
            let ppm = |dpi: u32| (dpi as f64 / 0.0254).round() as u32;
            encoder.set_pixel_dims(Some(png::PixelDimensions {
                xppu: ppm(size.dpi_x),
                yppu: ppm(size.dpi_y),
                unit: png::Unit::Meter,
            }));
            encoder.set_filter(png::Filter::Up);
            if matches!(options.source, ExportSource::Rgba(_)) {
                encoder.set_color(png::ColorType::Rgba);
            } else {
                // Both document renderers return opaque pixels.
                encoder.set_color(png::ColorType::Rgb);
                for i in 0..rgba.len() / 4 {
                    rgba.copy_within(4 * i..4 * i + 3, 3 * i);
                }
                rgba.truncate(rgba.len() / 4 * 3);
            }
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&rgba)?;
            writer.finish()?;
        }
        ExportFormat::Jpeg | ExportFormat::Zip => {
            let quality = if options.is_print() {
                90
            } else if options.desktop {
                75
            } else {
                92
            };
            let mut encoder = Encoder::new(&mut bytes, quality);
            encoder.set_density(PixelDensity {
                density: (size.dpi_x.try_into()?, size.dpi_y.try_into()?),
                unit: PixelDensityUnit::Inches,
            });
            encoder.encode(
                &rgba,
                size.width.try_into()?,
                size.height.try_into()?,
                ColorType::Rgba,
            )?;
        }
        ExportFormat::Tiff | ExportFormat::MultipageTiff => {
            return tiff::encode(size, &rgba, options.format == ExportFormat::Tiff);
        }
    }
    Ok(bytes)
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn export_display_annotations() {
    use evb_raster_io::{decode_png, DecodeLimits};
    use serde_json::json;
    use std::{cell::RefCell, fs, path::Path};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scratch = std::env::temp_dir().join(format!("evb-export-{}", std::process::id()));
    let request = json!({
        "inputs": [root.join("tests/fixtures/pdf-raster/policy.pdf")], "scratch": scratch,
        "job": { "kind": "image-export", "options": { "source": "pdf", "format": "png" } }
    });
    let progress = RefCell::new(Vec::new());
    let event = crate::run(
        &serde_json::to_vec(&request).unwrap(),
        &crate::Control::default(),
        &|done, total| progress.borrow_mut().push((done, total)),
    );
    let event = serde_json::to_value(event).unwrap();
    assert_eq!(event["type"], "result", "{event}");
    let result = &event["result"];
    let bytes = fs::read(scratch.join(result["output"].as_str().unwrap())).unwrap();
    fs::remove_dir_all(scratch).unwrap();
    assert_eq!(
        result["report"]["files"],
        json!([{"suffix":"","offset":0,"length":bytes.len()}])
    );
    assert_eq!(progress.into_inner(), [(0, 1), (1, 1)]);
    let image = decode_png(
        &bytes[..],
        DecodeLimits {
            max_pixels: 100_000,
            max_dimension: 500,
            max_compressed_bytes: 100_000,
        },
    )
    .unwrap()
    .rgb;
    assert_eq!((image.width(), image.height()), (417, 167));
    // Hidden layer, visible screen and printable squares, then a NoView square.
    for (x, color) in [
        (40, [255, 255, 255]),
        (125, [255, 0, 0]),
        (225, [255, 0, 0]),
        (330, [255, 255, 255]),
    ] {
        let i = (125 * image.width() + x) * 3;
        assert_eq!(image.data()[i..i + 3], color, "x={x}");
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn export_print_annotations_layers_and_jfif_density() {
    use evb_raster_io::{decode_png, DecodeLimits};
    use serde_json::json;
    use std::{fs, path::Path};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let policy_pdf = root.join("tests/fixtures/pdf-raster/policy.pdf");

    // 1. PNG print export verifies exact print-intent pixels and physical page size at 180 DPI.
    let scratch_png =
        std::env::temp_dir().join(format!("evb-export-print-png-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch_png);
    let request_png = json!({
        "inputs": [&policy_pdf],
        "scratch": &scratch_png,
        "job": { "kind": "image-export", "options": { "source": "pdf", "format": "png", "desktop": true, "print": true } }
    });
    let event = serde_json::to_value(crate::run(
        &serde_json::to_vec(&request_png).unwrap(),
        &crate::Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
    let result = &event["result"];
    let bytes = fs::read(scratch_png.join(result["output"].as_str().unwrap())).unwrap();
    fs::remove_dir_all(&scratch_png).unwrap();
    assert_eq!(
        result["report"]["pageSizes"],
        json!([{"widthPts": 100.0, "heightPts": 40.0}])
    );
    let image = decode_png(
        &bytes[..],
        DecodeLimits {
            max_pixels: 100_000,
            max_dimension: 500,
            max_compressed_bytes: 100_000,
        },
    )
    .unwrap()
    .rgb;
    assert_eq!((image.width(), image.height()), (250, 100));
    // Print intent: Print-only OCG blue, display-only annot white, printable red, NoView+Print red.
    for (x, color) in [
        (24, [0, 0, 255]),
        (75, [255, 255, 255]),
        (135, [255, 0, 0]),
        (198, [255, 0, 0]),
    ] {
        let i = (75 * image.width() + x) * 3;
        assert_eq!(image.data()[i..i + 3], color, "x={x}");
    }

    // 2. JPEG print export carries JFIF APP0 180x180 DPI density.
    let scratch_jpg =
        std::env::temp_dir().join(format!("evb-export-print-jpg-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch_jpg);
    let request_jpg = json!({
        "inputs": [&policy_pdf],
        "scratch": &scratch_jpg,
        "job": { "kind": "image-export", "options": { "source": "pdf", "format": "jpeg", "desktop": true, "print": true } }
    });
    let event = serde_json::to_value(crate::run(
        &serde_json::to_vec(&request_jpg).unwrap(),
        &crate::Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
    let result = &event["result"];
    let jpeg = fs::read(scratch_jpg.join(result["output"].as_str().unwrap())).unwrap();
    fs::remove_dir_all(&scratch_jpg).unwrap();
    assert!(jpeg.len() >= 18);
    assert_eq!(&jpeg[0..4], &[0xff, 0xd8, 0xff, 0xe0]);
    assert_eq!(&jpeg[6..11], b"JFIF\0");
    assert_eq!(jpeg[13], 1); // DPI units
    assert_eq!(u16::from_be_bytes([jpeg[14], jpeg[15]]), 180);
    assert_eq!(u16::from_be_bytes([jpeg[16], jpeg[17]]), 180);
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn export_encoded_batched_runs_parallel_and_preserves_order() {
    use std::{
        io,
        sync::{Arc, Condvar, Mutex},
        time::Duration,
    };

    struct MemHost {
        workers: usize,
        output: Arc<Mutex<Vec<u8>>>,
    }

    struct SharedWriter(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Host for MemHost {
        fn input_len(&self, _index: usize) -> io::Result<u64> {
            Err(io::ErrorKind::NotFound.into())
        }
        fn read_at(&self, _index: usize, _offset: u64, _buffer: &mut [u8]) -> io::Result<()> {
            Err(io::ErrorKind::NotFound.into())
        }
        fn create(&self, _name: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(SharedWriter(self.output.clone())))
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
            self.workers
        }
    }

    let options: ExportOptions = serde_json::from_value(serde_json::json!({
        "source": "pdf",
        "format": "png",
        "desktop": true,
        "print": true
    }))
    .unwrap();
    let pages = [1u32, 2, 3, 4];

    // Sequential baseline.
    let seq_out = Arc::new(Mutex::new(Vec::new()));
    let seq_host = MemHost {
        workers: 1,
        output: seq_out.clone(),
    };
    export_encoded_batched(
        &seq_host,
        &options,
        &pages,
        1,
        |p| Ok((p, 1024)),
        |p, _| Ok(format!("page-{p:02}").into_bytes()),
    )
    .unwrap();

    // Parallel run: require >= 2 workers concurrently inside `encode_page`.
    let par_out = Arc::new(Mutex::new(Vec::new()));
    let par_host = MemHost {
        workers: 4,
        output: par_out.clone(),
    };
    let gate = Arc::new((Mutex::new((0usize, 0usize)), Condvar::new()));
    rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap()
        .install(|| {
            export_encoded_batched(
                &par_host,
                &options,
                &pages,
                4,
                |p| Ok((p, 1024)),
                |p, _| {
                    let (lock, cv) = &*gate;
                    let mut state = lock.lock().unwrap();
                    state.0 += 1;
                    state.1 = state.1.max(state.0);
                    cv.notify_all();
                    if state.1 < 2 {
                        let _ = cv
                            .wait_timeout_while(state, Duration::from_secs(2), |s| s.1 < 2)
                            .unwrap();
                    } else {
                        drop(state);
                    }
                    lock.lock().unwrap().0 -= 1;
                    Ok(format!("page-{p:02}").into_bytes())
                },
            )
            .unwrap();
        });

    let peak_concurrent = gate.0.lock().unwrap().1;
    assert!(
        peak_concurrent >= 2,
        "expected parallel page encoding (>= 2 concurrent), observed {peak_concurrent}"
    );
    assert_eq!(*par_out.lock().unwrap(), *seq_out.lock().unwrap());
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn export_encoded_batched_stops_preparing_and_encoding_when_cancelled() {
    use std::{
        io,
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc, Mutex,
        },
    };

    struct CancelHost {
        workers: usize,
        cancelled: Arc<AtomicBool>,
        output: Arc<Mutex<Vec<u8>>>,
    }

    struct SharedWriter(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Host for CancelHost {
        fn input_len(&self, _index: usize) -> io::Result<u64> {
            Err(io::ErrorKind::NotFound.into())
        }
        fn read_at(&self, _index: usize, _offset: u64, _buffer: &mut [u8]) -> io::Result<()> {
            Err(io::ErrorKind::NotFound.into())
        }
        fn create(&self, _name: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(SharedWriter(self.output.clone())))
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
            if self.cancelled.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        }
        fn workers(&self) -> usize {
            self.workers
        }
        fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
            Some(self.cancelled.clone())
        }
    }

    let options: ExportOptions = serde_json::from_value(serde_json::json!({
        "source": "pdf",
        "format": "png",
        "desktop": true,
        "print": true
    }))
    .unwrap();
    let pages = [1u32, 2, 3, 4];

    // Cancel during prepare stops before preparing the rest of the wave or encoding anything.
    let cancelled = Arc::new(AtomicBool::new(false));
    let host = CancelHost {
        workers: 4,
        cancelled: cancelled.clone(),
        output: Arc::new(Mutex::new(Vec::new())),
    };
    let prepared = AtomicUsize::new(0);
    let encoded = AtomicUsize::new(0);
    let err = export_encoded_batched(
        &host,
        &options,
        &pages,
        4,
        |page| {
            prepared.fetch_add(1, Ordering::SeqCst);
            cancelled.store(true, Ordering::Relaxed);
            Ok((page, 1024))
        },
        |page, _| {
            encoded.fetch_add(1, Ordering::SeqCst);
            Ok(format!("page-{page}").into_bytes())
        },
    )
    .err()
    .expect("expected interrupted error");
    assert_eq!(
        err.downcast_ref::<io::Error>().map(io::Error::kind),
        Some(io::ErrorKind::Interrupted)
    );
    assert_eq!(prepared.load(Ordering::SeqCst), 1);
    assert_eq!(encoded.load(Ordering::SeqCst), 0);

    // Cancel mid-wave skips remaining queued pages inside the parallel batch.
    let cancelled = Arc::new(AtomicBool::new(false));
    let host = CancelHost {
        workers: 4,
        cancelled: cancelled.clone(),
        output: Arc::new(Mutex::new(Vec::new())),
    };
    let encoded = AtomicUsize::new(0);
    let err_kind = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap()
        .install(|| {
            export_encoded_batched(
                &host,
                &options,
                &pages,
                4,
                |page| Ok((page, 1024)),
                |page, _| {
                    encoded.fetch_add(1, Ordering::SeqCst);
                    cancelled.store(true, Ordering::Relaxed);
                    Ok(format!("page-{page}").into_bytes())
                },
            )
            .err()
            .and_then(|err| err.downcast_ref::<io::Error>().map(io::Error::kind))
        });
    assert_eq!(err_kind, Some(io::ErrorKind::Interrupted));
    assert_eq!(
        encoded.load(Ordering::SeqCst),
        1,
        "mid-wave cancel must skip unstarted pages in the active wave"
    );
}
