//! A single stream holds either a ZIP or consecutive complete images. The host
//! publishes ranges only after the entire job succeeds.
mod pdf;
mod tiff;

use crate::Result;
use evb_native_support::job::Host;
use jpeg_encoder::{ColorType, Encoder, PixelDensity, PixelDensityUnit};
use serde::{Deserialize, Serialize};
use std::io::Write;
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
            export_decoded(host, options, &pages, |number| {
                let page = document.page(number as usize, |name| {
                    let i = names
                        .iter()
                        .position(|n| n == name)
                        .ok_or_else(|| Error::Missing(name.to_owned()))?;
                    Ok(host.input(i + 1)?)
                })?;
                let dpi = u32::from(page.dpi());
                let image = evb_djvu::render(page, &render)?.ok_or("Missing DjVu image")?;
                Ok((
                    RasterSize {
                        width: image.width.try_into()?,
                        height: image.height.try_into()?,
                        dpi_x: dpi,
                        dpi_y: dpi,
                    },
                    image.bytes,
                ))
            })
        }
        ExportSource::Rgba(sizes) if sizes.len() == inputs => {
            let pages = options.pages(inputs.try_into()?)?;
            export_decoded(host, options, &pages, |page| {
                let i = page as usize - 1;
                let size = sizes[i];
                if host.input_len(i)? != size.bytes()? as u64 {
                    return Err("Unexpected RGBA image length".into());
                }
                Ok((size, host.input(i)?))
            })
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

/// A decoder supplies upright, straight RGBA8 for one 1-based page at a time.
fn export_decoded(
    host: &impl Host,
    options: &ExportOptions,
    pages: &[u32],
    mut decode: impl FnMut(u32) -> Result<(RasterSize, Vec<u8>)>,
) -> Result<ExportReport> {
    export_encoded(host, options, pages, |page| {
        let (size, rgba) = decode(page)?;
        if size.bytes()? != rgba.len() {
            return Err("Unexpected decoded image length".into());
        }
        encode(options, size, rgba)
    })
}

/// Streams already-encoded bytes for one 1-based page at a time into the output container.
pub(super) fn export_encoded(
    host: &impl Host,
    options: &ExportOptions,
    pages: &[u32],
    mut encode_page: impl FnMut(u32) -> Result<Vec<u8>>,
) -> Result<ExportReport> {
    let total = pages.len() as u32
        * if options.format == ExportFormat::MultipageTiff {
            2
        } else {
            1
        };
    host.progress(0, total)?;
    let mut output = std::io::BufWriter::new(host.create("output")?);
    let mut report = ExportReport::default();
    type WritePage<'a> = dyn FnMut(String, String, &[u8]) -> Result<()> + 'a;
    let mut visit = |write: &mut WritePage<'_>| -> Result<()> {
        for (index, &page) in pages.iter().enumerate() {
            let name = format!("image-{page}");
            let suffix = options.suffix(index, page, pages.len());
            let bytes = if let Some(bytes) = host.scratch(&name)? {
                bytes
            } else {
                let encoded = encode_page(page)?;
                host.checkpoint(&name, &encoded)?;
                encoded
            };
            write(name, suffix, &bytes)?;
            host.progress(index as u32 + 1, total)?;
        }
        Ok(())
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
