use super::{
    export_encoded_batched, tiff, ExportDpiLimit, ExportFormat, ExportOptions, ExportPageSize,
    ExportReport, RasterSize, Result,
};
use evb_native_support::{job::Host, NativeError, NativeErrorCode};
use evb_pdf_page_ops::{
    job_source, page_export_dpi, page_picture_bytes, page_slice, ClippedPageCoverage,
    ExportPageCoverage, ExportPageDpi,
};
use evb_pdf_reader::{
    page_geometry::{resolve_page_rotation, resolve_page_user_unit, resolve_page_view},
    pdf_source::viewer::{appearances::Intent, PageRead, ViewerSourceSession},
    types::{PageTreeResolver, PdfRect},
};
use evb_pdf_tile::{
    ImageBudget, SinglePageSlice, TileBackground, MAX_TILE_HEIGHT, MAX_TILE_PIXELS, MAX_TILE_WIDTH,
};
use jpeg_encoder::{ColorType, Encoder, PixelDensity, PixelDensityUnit};
use std::{
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
};

// Strip-rendered export edge ceiling (well below JPEG's u16::MAX = 65,535; covers A0 @ 300 DPI,
// A4 @ 1200 DPI, and A3 @ 600 DPI with zero DPI drop).
const MAX_EDGE: u32 = 32_768;
const DEFAULT_EXPORT_DPI: u64 = 300;
// Per-page pixel ceilings: strip-streamed PNG/TIFF hold only one 8.5 MP strip in RAM; JPEG/Zip
// buffers RGB8 (3 B/px) before encoding.
const EXPORT_STRIP_MAX_PIXELS: u64 = 256_000_000;
const EXPORT_BUFFERED_MAX_PIXELS: u64 = 160_000_000;
// Print raster policy: 180 physical DPI unless the job names another, JPEG u16 edge cap, 64 MP per page & job, 100 pages.
const PRINT_DPI: u32 = 180;
const PRINT_MAX_PAGES: u32 = 100;
const PRINT_MAX_EDGE: u32 = u16::MAX as u32;
const PRINT_MAX_PIXELS: u64 = 64_000_000;

fn too_large(message: impl Into<String>) -> Box<dyn std::error::Error> {
    Box::new(NativeError::new(NativeErrorCode::TooLarge, message))
}

fn probes(count: usize) -> Vec<usize> {
    let n = count.min(8);
    (0..n)
        .map(|i| (i as f64 / (n - 1).max(1) as f64 * (count - 1) as f64).round() as usize)
        .collect()
}

fn export_requested_dpi(detected: Option<u64>) -> u32 {
    detected
        .unwrap_or(DEFAULT_EXPORT_DPI)
        .clamp(72, u64::from(u32::MAX)) as u32
}

fn picture_resolution(
    sampled_scan_dpi: Option<u64>,
    evidence: Option<ExportPageDpi>,
    mixed_if_clipped: impl FnOnce() -> bool,
) -> Option<u64> {
    let Some(evidence) = evidence else {
        return sampled_scan_dpi;
    };
    let mixed_dpi = evidence
        .picture_dpi
        .unwrap_or(DEFAULT_EXPORT_DPI)
        .max(DEFAULT_EXPORT_DPI);
    match evidence.coverage {
        ExportPageCoverage::Mixed => Some(mixed_dpi),
        ExportPageCoverage::CheckClippedXObjects
            if export_requested_dpi(Some(mixed_dpi)) != export_requested_dpi(sampled_scan_dpi)
                && mixed_if_clipped() =>
        {
            Some(mixed_dpi)
        }
        _ => evidence
            .bilevel_scan_dpi
            // Fax-like scans keep the established floor, finer ones all their pixels.
            .map(|scan| {
                scan.max(sampled_scan_dpi.map_or(DEFAULT_EXPORT_DPI, |s| s.min(DEFAULT_EXPORT_DPI)))
            })
            .or(sampled_scan_dpi),
    }
}

/// A 1-bit scan on an oversized page box loses nothing at its own resolution,
/// so the raster limit only counts when it falls below that.
fn keep_scan_pixels(
    evidence: Option<ExportPageDpi>,
    (dpi, limit): (u32, Option<ExportDpiLimit>),
) -> (u32, Option<ExportDpiLimit>) {
    match evidence.and_then(|e| e.bilevel_scan_dpi) {
        Some(scan) if limit.is_some() && scan <= u64::from(dpi) => {
            (dpi.min(export_requested_dpi(Some(scan))), None)
        }
        _ => (dpi, limit),
    }
}

fn scaled_edge(points: f64, dpi: u32) -> Option<u32> {
    let raw = points * f64::from(dpi) / 72.0;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let nearest = raw.round();
    let scaled = if nearest >= 1.0 && (raw - nearest).abs() <= 1e-9 {
        nearest
    } else {
        raw.ceil()
    };
    if !scaled.is_finite() || scaled <= 0.0 || scaled > f64::from(u32::MAX) {
        return None;
    }
    Some((scaled as u32).max(1))
}

fn resolution_for_pages(
    detected: Option<u64>,
    pages: &[(f64, f64)],
    max_edge: u32,
    max_pixels: u64,
) -> Result<(u32, Option<ExportDpiLimit>)> {
    let requested = export_requested_dpi(detected);
    let fits = |dpi: u32| -> bool {
        pages.iter().all(|&(w_pts, h_pts)| {
            let (Some(w), Some(h)) = (scaled_edge(w_pts, dpi), scaled_edge(h_pts, dpi)) else {
                return false;
            };
            w <= max_edge
                && h <= max_edge
                && u64::from(w).saturating_mul(u64::from(h)) <= max_pixels
        })
    };
    if requested <= 1200 && fits(requested) {
        return Ok((requested, None));
    }
    let mut dpi = requested.min(1200);
    for &(w_pts, h_pts) in pages {
        let longest = w_pts.max(h_pts);
        if !(longest.is_finite() && longest > 0.) {
            return Err(too_large("Image exceeds the export raster limit"));
        }
        let by_edge = (max_edge as f64 * 72. / longest).floor();
        let area = w_pts * h_pts;
        let by_area = if area.is_finite() && area > 0. {
            ((max_pixels as f64 / area).sqrt() * 72.).floor()
        } else {
            0.
        };
        dpi = dpi.min(by_edge.min(by_area).max(0.) as u32);
    }
    while dpi > 0 && !fits(dpi) {
        dpi -= 1;
    }
    if dpi == 0 {
        return Err(too_large("Image exceeds the export raster limit"));
    }
    Ok((
        dpi,
        Some(ExportDpiLimit {
            requested_dpi: requested,
            used_dpi: dpi,
            page_count: pages.len().try_into()?,
        }),
    ))
}

#[cfg(test)]
fn resolution(detected: Option<u64>, longest: f64) -> u32 {
    resolution_for_pages(
        detected,
        &[(longest, 72.0)],
        MAX_EDGE,
        EXPORT_STRIP_MAX_PIXELS,
    )
    .map(|(dpi, _)| dpi)
    .unwrap_or(1)
}

struct Page {
    picture_bytes: usize,
    view: PdfRect,
    unit: f64,
    rotation: i64,
    exact_pixels: Option<(u32, u32)>,
}

impl Page {
    fn physical_points(&self) -> (f64, f64) {
        let width = self.view.width() * self.unit;
        let height = self.view.height() * self.unit;
        if matches!(self.rotation, 90 | 270) {
            (height, width)
        } else {
            (width, height)
        }
    }

    fn exact_scan_pixels(
        &self,
        evidence: Option<ExportPageDpi>,
        dpi: u32,
        limit: Option<ExportDpiLimit>,
        max_edge: u32,
        max_pixels: u64,
    ) -> Option<(u32, u32)> {
        if limit.is_some() {
            return None;
        }
        let evidence = evidence?;
        if evidence.source_dpi != Some(u64::from(dpi)) {
            return None;
        }
        let (x_px, y_px) = evidence.full_page_scan_pixels?;
        let (width, height) = if matches!(self.rotation, 90 | 270) {
            (y_px, x_px)
        } else {
            (x_px, y_px)
        };
        let pixels = u64::from(width).saturating_mul(u64::from(height));
        (width <= max_edge && height <= max_edge && pixels > 0 && pixels <= max_pixels)
            .then_some((width, height))
    }

    fn size(&self, dpi: u32) -> Result<RasterSize> {
        if let Some((width, height)) = self.exact_pixels {
            return Ok(RasterSize {
                width,
                height,
                dpi_x: dpi,
                dpi_y: dpi,
            });
        }
        let (width_pts, height_pts) = self.physical_points();
        let edge = |points: f64| -> Result<u32> {
            scaled_edge(points, dpi)
                .ok_or_else(|| too_large("Image exceeds the export raster limit"))
        };
        Ok(RasterSize {
            width: edge(width_pts)?,
            height: edge(height_pts)?,
            dpi_x: dpi,
            dpi_y: dpi,
        })
    }

    /// About what `encode_page` holds at its peak: the pictures it decodes, one
    /// RGBA strip, and all of the RGB for JPEG. A scan drawn smaller than it is
    /// decodes `picture_bytes`, not the pixels of the page.
    fn working_set(
        &self,
        options: &ExportOptions,
        dpi: u32,
        picture_bytes: Option<u64>,
    ) -> Result<u64> {
        let size = self.size(dpi)?;
        let pixels = u64::from(size.width).saturating_mul(u64::from(size.height));
        let strip = pixels.min(u64::from(MAX_TILE_PIXELS));
        let rgb = pixels.saturating_mul(3);
        let pictures = picture_bytes.unwrap_or(0).max(rgb);
        let buffered = match options.format {
            ExportFormat::Jpeg | ExportFormat::Zip => rgb,
            ExportFormat::Png | ExportFormat::Tiff | ExportFormat::MultipageTiff => 0,
        };
        Ok(pictures
            .saturating_add(buffered)
            .saturating_add(strip.saturating_mul(4)))
    }

    /// Renders the page one horizontal strip at a time (at most `MAX_TILE_PIXELS` per tile)
    /// and passes each full-width RGBA8 strip to `on_strip`, keeping peak RAM O(one strip).
    fn render_strips(
        &self,
        dpi: u32,
        max_edge: u32,
        max_pixels: u64,
        slice: Vec<u8>,
        cancel: Option<&AtomicBool>,
        mut on_strip: impl FnMut(&mut [u8]) -> Result<()>,
    ) -> Result<RasterSize> {
        let size = self.size(dpi)?;
        let pixels = u64::from(size.width).saturating_mul(u64::from(size.height));
        if size.width.max(size.height) > max_edge || pixels == 0 || pixels > max_pixels {
            return Err(too_large("Image exceeds the export raster limit"));
        }
        let cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Relaxed));
        if cancelled() {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
        }
        let budget = ImageBudget::for_job(self.picture_bytes).with_smaller_jpx();
        let mut pdf = SinglePageSlice::open_with_image_budget(slice, budget)?;
        let (sx, sy) = if self.exact_pixels.is_some() {
            if matches!(self.rotation, 90 | 270) {
                (
                    f64::from(size.height) / self.view.width(),
                    f64::from(size.width) / self.view.height(),
                )
            } else {
                (
                    f64::from(size.width) / self.view.width(),
                    f64::from(size.height) / self.view.height(),
                )
            }
        } else {
            let s = self.unit * f64::from(dpi) / 72.;
            (s, s)
        };
        let PdfRect { x1, x2, y1, y2 } = self.view;
        let transform = match self.rotation {
            90 => [0., sx, sy, 0., -y1 * sy, -x1 * sx],
            180 => [-sx, 0., 0., sy, x2 * sx, -y1 * sy],
            270 => [0., -sx, -sy, 0., y2 * sy, x2 * sx],
            _ => [sx, 0., 0., -sy, -x1 * sx, y2 * sy],
        };
        let tile_width = size.width.min(MAX_TILE_WIDTH);
        let tile_height = (MAX_TILE_PIXELS / tile_width).clamp(1, MAX_TILE_HEIGHT);
        if tile_width >= size.width {
            for y in (0..size.height).step_by(tile_height as usize) {
                if cancelled() {
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
                }
                let mut matrix = transform;
                matrix[5] -= y as f64;
                let mut tile = pdf
                    .render_tile(
                        size.width,
                        tile_height.min(size.height - y),
                        TileBackground::OpaqueWhite,
                        matrix,
                    )?
                    .complete()?;
                on_strip(&mut tile)?;
            }
            return Ok(size);
        }
        let stride = size.width as usize * 4;
        for y in (0..size.height).step_by(tile_height as usize) {
            if cancelled() {
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
            }
            let th = tile_height.min(size.height - y);
            let mut strip = vec![0u8; th as usize * stride];
            for x in (0..size.width).step_by(tile_width as usize) {
                if cancelled() {
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
                }
                let tw = tile_width.min(size.width - x);
                let mut matrix = transform;
                matrix[4] -= x as f64;
                matrix[5] -= y as f64;
                let tile = pdf
                    .render_tile(tw, th, TileBackground::OpaqueWhite, matrix)?
                    .complete()?;
                let tile_stride = tw as usize * 4;
                for row in 0..th as usize {
                    let dst_offset = row * stride + x as usize * 4;
                    let src_offset = row * tile_stride;
                    strip[dst_offset..dst_offset + tile_stride]
                        .copy_from_slice(&tile[src_offset..src_offset + tile_stride]);
                }
            }
            on_strip(&mut strip)?;
        }
        Ok(size)
    }

    fn encode_page(
        &self,
        options: &ExportOptions,
        dpi: u32,
        max_edge: u32,
        max_pixels: u64,
        slice: Vec<u8>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>> {
        let size = self.size(dpi)?;
        match options.format {
            ExportFormat::Png => {
                let mut bytes = Vec::new();
                {
                    let mut encoder = png::Encoder::new(&mut bytes, size.width, size.height);
                    let ppm = |d: u32| (d as f64 / 0.0254).round() as u32;
                    encoder.set_pixel_dims(Some(png::PixelDimensions {
                        xppu: ppm(size.dpi_x),
                        yppu: ppm(size.dpi_y),
                        unit: png::Unit::Meter,
                    }));
                    encoder.set_filter(png::Filter::Up);
                    encoder.set_color(png::ColorType::Rgb);
                    let mut writer = encoder.write_header()?;
                    let mut stream = writer.stream_writer()?;
                    self.render_strips(dpi, max_edge, max_pixels, slice, cancel, |rgba| {
                        let pixels = rgba.len() / 4;
                        for i in 0..pixels {
                            rgba.copy_within(4 * i..4 * i + 3, 3 * i);
                        }
                        stream.write_all(&rgba[..pixels * 3])?;
                        Ok(())
                    })?;
                    stream.finish()?;
                    writer.finish()?;
                }
                Ok(bytes)
            }
            ExportFormat::Tiff | ExportFormat::MultipageTiff => {
                let mut encoder =
                    tiff::StripEncoder::new(size, options.format == ExportFormat::Tiff);
                self.render_strips(dpi, max_edge, max_pixels, slice, cancel, |rgba| {
                    encoder.push_rgba_rows(rgba)
                })?;
                encoder.finish()
            }
            ExportFormat::Jpeg | ExportFormat::Zip => {
                let rgb_bytes = (size.width as usize)
                    .checked_mul(size.height as usize)
                    .and_then(|p| p.checked_mul(3))
                    .ok_or_else(|| too_large("Image exceeds the export raster limit"))?;
                let mut rgb = Vec::new();
                rgb.try_reserve_exact(rgb_bytes)?;
                self.render_strips(dpi, max_edge, max_pixels, slice, cancel, |rgba| {
                    let pixels = rgba.len() / 4;
                    for i in 0..pixels {
                        rgba.copy_within(4 * i..4 * i + 3, 3 * i);
                    }
                    rgb.extend_from_slice(&rgba[..pixels * 3]);
                    Ok(())
                })?;
                let quality = if options.is_print() {
                    90
                } else if options.desktop {
                    75
                } else {
                    92
                };
                let mut bytes = Vec::new();
                let mut encoder = Encoder::new(&mut bytes, quality);
                encoder.set_density(PixelDensity {
                    density: (size.dpi_x.try_into()?, size.dpi_y.try_into()?),
                    unit: PixelDensityUnit::Inches,
                });
                encoder.encode(
                    &rgb,
                    size.width.try_into()?,
                    size.height.try_into()?,
                    ColorType::Rgb,
                )?;
                Ok(bytes)
            }
        }
    }
}

pub(super) fn export(host: &impl Host, options: &ExportOptions) -> Result<ExportReport> {
    let len = host.input_len(0)?;
    let mut session = ViewerSourceSession::persistent(job_source(host, 0), len)?;
    let count = {
        let (source, _) = session.page(1, PageRead::Geometry)?;
        PageTreeResolver::new(&source)?.page_count()
    };
    let print = options.is_print();
    // Bound the raster job before expanding an implicit all-pages selection.
    let requested = options
        .page_numbers
        .as_ref()
        .map_or(count as usize, Vec::len);
    if print && requested > PRINT_MAX_PAGES as usize {
        return Err(too_large(format!(
            "Printable PDF exceeds the {PRINT_MAX_PAGES}-page raster limit"
        )));
    }
    let pages = options.pages(count)?;
    // GDI requests one sheet or a small group of selected PNG sheets at the
    // printer's resolution and uses the original physical page size. Other
    // print routes rely on the original oversized-job refusal.
    let gdi_group = print
        && options.desktop
        && options.format == ExportFormat::Png
        && options.page_numbers.is_some()
        && options.print_dpi.is_some();
    let gdi_sheet = gdi_group
        || (print
            && options.desktop
            && options.format == ExportFormat::Png
            && options.page_numbers.as_ref().is_some_and(|p| p.len() == 1));
    let print_dpi = options.print_dpi.unwrap_or(PRINT_DPI);
    let mut print_clamped: Option<ExportDpiLimit> = None;
    let mut geometry = std::collections::HashMap::new();
    let mut resolutions = std::collections::HashMap::new();
    let mut total_print_pixels = 0u64;
    let cancel = host.cancel_flag();
    let cancel_ref = cancel.as_deref();
    let mut page_sizes = print.then(|| Vec::with_capacity(pages.len()));
    let picture_bytes = host.picture_bytes();
    let max_slice = ImageBudget::for_job(picture_bytes).slice_bytes();
    for &page in &pages {
        if cancel_ref.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
        }
        let (source, id) = session.page(page, PageRead::Geometry)?;
        let view = resolve_page_view(&source, id)?;
        let unit = resolve_page_user_unit(&source, id)?;
        let rotation = resolve_page_rotation(&source, id)?;
        let info = Page {
            picture_bytes,
            view,
            unit,
            rotation,
            exact_pixels: None,
        };
        if print {
            let page_dpi = if gdi_sheet {
                let (resolved, limit) = resolution_for_pages(
                    Some(print_dpi.into()),
                    &[info.physical_points()],
                    PRINT_MAX_EDGE,
                    PRINT_MAX_PIXELS,
                )?;
                resolutions.insert(page, resolved);
                if let Some(limit) = limit {
                    if let Some(report) = &mut print_clamped {
                        report.requested_dpi = report.requested_dpi.max(limit.requested_dpi);
                        report.used_dpi = report.used_dpi.min(limit.used_dpi);
                        report.page_count += 1;
                    } else {
                        print_clamped = Some(limit);
                    }
                }
                resolved
            } else {
                print_dpi
            };
            let size = info.size(page_dpi)?;
            let page_pixels = u64::from(size.width) * u64::from(size.height);
            if size.width.max(size.height) > PRINT_MAX_EDGE || page_pixels > PRINT_MAX_PIXELS {
                return Err(too_large(format!(
                    "Printable page {page} raster ({}x{}) exceeds the print raster limit",
                    size.width, size.height
                )));
            }
            if !gdi_group {
                total_print_pixels = total_print_pixels.saturating_add(page_pixels);
                if total_print_pixels > PRINT_MAX_PIXELS {
                    return Err(too_large(format!(
                        "Printable document total pixels exceed the {PRINT_MAX_PIXELS}-pixel print limit"
                    )));
                }
            }
            let (width_pts, height_pts) = info.physical_points();
            if let Some(sizes) = page_sizes.as_mut() {
                sizes.push(ExportPageSize {
                    width_pts,
                    height_pts,
                });
            }
        }
        geometry.insert(page, info);
    }
    let (dpi, max_edge, max_pixels, intent, dpi_clamped) = if print {
        (
            print_dpi,
            PRINT_MAX_EDGE,
            PRINT_MAX_PIXELS,
            Intent::Print,
            print_clamped,
        )
    } else {
        // Preserve the original book-wide scan probes. Reuse their evidence
        // when choosing the resolution of individual mixed/text pages.
        let mut sampled = std::collections::HashMap::new();
        let detected = probes(pages.len())
            .into_iter()
            .filter_map(|i| {
                let page = pages[i];
                let evidence = page_export_dpi(&mut session, page, geometry[&page].view)
                    .ok()
                    .flatten();
                session.finish_request();
                sampled.insert(page, evidence);
                evidence.and_then(|e| e.source_dpi)
            })
            .max();
        let max_pixels = match options.format {
            ExportFormat::Png | ExportFormat::Tiff | ExportFormat::MultipageTiff => {
                EXPORT_STRIP_MAX_PIXELS
            }
            ExportFormat::Jpeg | ExportFormat::Zip => EXPORT_BUFFERED_MAX_PIXELS,
        };
        let source = job_source(host, 0);
        let clipped = ClippedPageCoverage::new(&source, len);
        let mut clamped: Option<ExportDpiLimit> = None;
        for &page in &pages {
            if cancel_ref.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
            }
            let evidence = sampled.remove(&page).unwrap_or_else(|| {
                let evidence = page_export_dpi(&mut session, page, geometry[&page].view)
                    .ok()
                    .flatten();
                session.finish_request();
                evidence
            });
            let requested = picture_resolution(detected, evidence, || {
                clipped.is_mixed(page).unwrap_or(false)
            });
            let (dpi, limit) = keep_scan_pixels(
                evidence,
                resolution_for_pages(
                    requested,
                    &[geometry[&page].physical_points()],
                    MAX_EDGE,
                    max_pixels,
                )?,
            );
            if let Some(info) = geometry.get_mut(&page) {
                info.exact_pixels =
                    info.exact_scan_pixels(evidence, dpi, limit, MAX_EDGE, max_pixels);
            }
            resolutions.insert(page, dpi);
            if let Some(limit) = limit {
                if let Some(report) = &mut clamped {
                    report.requested_dpi = report.requested_dpi.max(limit.requested_dpi);
                    report.used_dpi = report.used_dpi.min(limit.used_dpi);
                    report.page_count += 1;
                } else {
                    clamped = Some(limit);
                }
            }
        }
        (0, MAX_EDGE, max_pixels, Intent::Display, clamped)
    };
    let page_dpi = |page: u32| resolutions.get(&page).copied().unwrap_or(dpi);
    let mut report = export_encoded_batched(
        host,
        options,
        &pages,
        host.workers(),
        |page| {
            let slice = page_slice(&mut session, page, intent, max_slice)?;
            let pictures = page_picture_bytes(&mut session, page).ok().flatten();
            session.finish_request();
            let weight = geometry[&page]
                .working_set(options, page_dpi(page), pictures)?
                .saturating_add(slice.len() as u64);
            Ok((slice, weight))
        },
        |page, slice| {
            geometry[&page].encode_page(
                options,
                page_dpi(page),
                max_edge,
                max_pixels,
                slice,
                cancel_ref,
            )
        },
    )?;
    report.page_sizes = page_sizes;
    report.dpi_clamped = dpi_clamped;
    Ok(report)
}

#[cfg(test)]
#[test]
fn recorded_resolution() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../protocol-fixtures/image-export.json")).unwrap();
    for sample in fixture["dpi"].as_array().unwrap() {
        let pages = sample["pages"].as_array().unwrap();
        let selected = probes(pages.len());
        assert_eq!(
            serde_json::json!(selected.iter().map(|i| i + 1).collect::<Vec<_>>()),
            sample["probes"]
        );
        let longest = pages
            .iter()
            .map(|p| p[0].as_f64().unwrap().max(p[1].as_f64().unwrap()))
            .fold(0f64, f64::max);
        let dpi = resolution(
            selected.iter().filter_map(|&i| pages[i][2].as_u64()).max(),
            longest,
        );
        assert_eq!(dpi, sample["dpi"].as_u64().unwrap() as u32);
        let size = Page {
            picture_bytes: 512 << 20,
            view: PdfRect {
                x1: 0.,
                y1: 0.,
                x2: pages[0][0].as_f64().unwrap(),
                y2: pages[0][1].as_f64().unwrap(),
            },
            unit: 1.,
            rotation: 90,
            exact_pixels: None,
        }
        .size(dpi)
        .unwrap();
        assert_eq!(
            sample["size"],
            serde_json::json!({"width":size.width,"height":size.height})
        );
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod print_tests {
    use super::{
        keep_scan_pixels, page_picture_bytes, picture_resolution, resolution_for_pages,
        ExportDpiLimit, ExportPageCoverage, ExportPageDpi, Page, PdfRect, ViewerSourceSession,
        EXPORT_STRIP_MAX_PIXELS, MAX_EDGE, PRINT_MAX_PIXELS,
    };
    use evb_raster_io::{decode_png, DecodeLimits};
    use serde_json::{json, Value};
    use std::fs;

    fn build_raw_pdf(pages_extra: &str, page_defs: &[(&str, &str)]) -> Vec<u8> {
        build_raw_pdf_with_extras(pages_extra, page_defs, &[])
    }

    fn build_raw_pdf_with_extras(
        pages_extra: &str,
        page_defs: &[(&str, &str)],
        extra_objects: &[String],
    ) -> Vec<u8> {
        let mut objects: Vec<String> = Vec::new();
        // Object 1: Catalog, Object 2: Pages
        objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
        let mut kids = Vec::new();
        let mut page_entries = Vec::new();
        let mut next_id = 3usize;
        for (dict_body, stream_body) in page_defs {
            let page_id = next_id;
            let content_id = next_id + 1;
            next_id += 2;
            kids.push(format!("{page_id} 0 R"));
            page_entries.push((
                format!("<< /Type /Page /Parent 2 0 R /Contents {content_id} 0 R {dict_body} >>"),
                format!(
                    "<< /Length {} >>\nstream\n{stream_body}\nendstream",
                    stream_body.len()
                ),
            ));
        }
        objects.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {} {pages_extra} >>",
            kids.join(" "),
            page_defs.len()
        ));
        for (page_obj, content_obj) in page_entries {
            objects.push(page_obj);
            objects.push(content_obj);
        }
        objects.extend_from_slice(extra_objects);
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }

    fn run_print_job(tag: &str, pdf_bytes: &[u8], format: &str) -> (Value, Option<Vec<u8>>) {
        run_print_selection(tag, pdf_bytes, format, None)
    }

    fn run_print_selection(
        tag: &str,
        pdf_bytes: &[u8],
        format: &str,
        pages: Option<&[u32]>,
    ) -> (Value, Option<Vec<u8>>) {
        run_selection(tag, pdf_bytes, format, pages, true)
    }

    fn run_selection(
        tag: &str,
        pdf_bytes: &[u8],
        format: &str,
        pages: Option<&[u32]>,
        print: bool,
    ) -> (Value, Option<Vec<u8>>) {
        run_selection_on_host(tag, pdf_bytes, format, pages, print, true)
    }

    fn run_selection_on_host(
        tag: &str,
        pdf_bytes: &[u8],
        format: &str,
        pages: Option<&[u32]>,
        print: bool,
        desktop: bool,
    ) -> (Value, Option<Vec<u8>>) {
        let mut options =
            json!({ "source": "pdf", "format": format, "desktop": desktop, "print": print });
        if let Some(pages) = pages {
            options["pageNumbers"] = json!(pages);
        }
        run_options(tag, pdf_bytes, options)
    }

    fn run_options(tag: &str, pdf_bytes: &[u8], options: Value) -> (Value, Option<Vec<u8>>) {
        let dir = std::env::temp_dir().join(format!("evb-print-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("input.pdf");
        let scratch = dir.join("scratch");
        fs::write(&input, pdf_bytes).unwrap();
        let request = json!({
            "inputs": [&input],
            "scratch": &scratch,
            "job": { "kind": "image-export", "options": options }
        });
        let event = serde_json::to_value(crate::run(
            &serde_json::to_vec(&request).unwrap(),
            &crate::Control::default(),
            &|_, _| {},
        ))
        .unwrap();
        let output = event["result"]["output"]
            .as_str()
            .map(|rel| fs::read(scratch.join(rel)).unwrap());
        let _ = fs::remove_dir_all(&dir);
        (event, output)
    }

    fn inline_gray_image(width: u32, height: u32, placement: &str) -> String {
        format!(
            "q {placement} cm BI /W {width} /H {height} /BPC 8 /CS /G ID\n{} EI Q",
            "A".repeat((width * height) as usize),
        )
    }

    fn png_size(bytes: &[u8]) -> (u32, u32) {
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let dim = |i| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
        (dim(16), dim(20))
    }

    fn png_pages(pdf: &[u8], pages: &[u32], print: bool) -> Vec<Vec<u8>> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let tag = format!(
            "picture-page-resolution-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let (event, output) = run_selection(&tag, pdf, "png", Some(pages), print);
        assert_eq!(event["type"], "result", "{event}");
        let bytes = output.unwrap();
        event["result"]["report"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                let a = f["offset"].as_u64().unwrap() as usize;
                let n = f["length"].as_u64().unwrap() as usize;
                bytes[a..a + n].to_vec()
            })
            .collect()
    }

    #[test]
    fn a_scan_that_is_drawn_smaller_weighs_what_it_decodes() {
        let page = "/MediaBox [0 0 396 576] /Resources << /XObject << /Im 7 0 R >> >>";
        let mask = "/MediaBox [0 0 396 576] /Resources << /XObject << /Im 8 0 R >> >>";
        let draw = "q 396 0 0 576 0 0 cm /Im Do Q";
        let image = |kind: &str| {
            format!(
                "<< /Type /XObject /Subtype /Image /Width 6600 /Height 9600 {kind} /Length 1 >>\nstream\nA\nendstream"
            )
        };
        let pdf = build_raw_pdf_with_extras(
            "",
            &[(page, draw), (mask, draw)],
            &[
                image("/ColorSpace /DeviceRGB /BitsPerComponent 8"),
                image("/ColorSpace /DeviceGray /BitsPerComponent 1"),
            ],
        );
        let mut session =
            ViewerSourceSession::persistent(pdf.as_slice(), pdf.len() as u64).unwrap();
        let options = serde_json::from_value(json!({ "source": "pdf", "format": "png" })).unwrap();
        let paper = Page {
            picture_bytes: 512 << 20,
            view: PdfRect {
                x1: 0.,
                y1: 0.,
                x2: 396.,
                y2: 576.,
            },
            unit: 1.,
            rotation: 0,
            exact_pixels: None,
        };
        let drawn = 990 * 1440;
        let mut weigh = |number| {
            let pictures = page_picture_bytes(&mut session, number).unwrap();
            paper.working_set(&options, 180, pictures).unwrap()
        };
        // RGB at 1200 dpi.
        assert_eq!(weigh(1), 6600 * 9600 * 3 + drawn * 4);
        // The same scan in black and white is an eighth of a byte per pixel.
        assert_eq!(weigh(2), 6600 * 9600 / 8 + drawn * 4);
        assert_eq!(
            paper.working_set(&options, 180, None).unwrap(),
            drawn * (3 + 4)
        );
    }

    #[test]
    fn picture_export_overlay_and_invisible_ocr() {
        let scan = inline_gray_image(144, 144, "144 0 0 144 0 0");
        let page = "/MediaBox [0 0 144 144] /Resources << /ExtGState << /Zero << /ca 0 >> >> /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";
        let note =
            "/Annots [<< /Type /Annot /Subtype /Text /Rect [10 10 35 35] /Contents (Note) >>]";
        let hidden =
            "/Annots [<< /Type /Annot /Subtype /Text /F 2 /Rect [10 10 35 35] /Contents (Note) >>]";
        let square =
            "/Annots [<< /Type /Annot /Subtype /Square /Rect [10 10 35 35] /AP << /N 5 0 R >> >>]";
        let ap = "0 0 25 25 re f";
        let appearance = format!("<< /Type /XObject /Subtype /Form /BBox [0 0 25 25] /Length {} >>\nstream\n{ap}\nendstream", ap.len());
        for (paint, extra, side) in [
            ("", "", 144),
            ("BT /F1 9 Tf 3 Tr 20 80 Td (OCR) Tj ET", "", 144),
            ("/Zero gs BT /F1 9 Tf 20 80 Td (OCR) Tj ET", "", 144),
            ("BT /F1 9 Tf 20 80 Td (Fine text) Tj ET", "", 600),
            ("0.2 w 5 5 m 120 110 l S", "", 600),
            ("", note, 600),
            ("", square, 600),
            ("", hidden, 144),
        ] {
            let pdf = build_raw_pdf_with_extras(
                "",
                &[(
                    &format!("{page} {extra}"),
                    &format!("1 g 0 0 144 144 re f 0 g {scan} {paint}"),
                )],
                std::slice::from_ref(&appearance),
            );
            assert_eq!(
                png_size(&png_pages(&pdf, &[1], false)[0]),
                (side, side),
                "{paint} {extra}"
            );
        }
    }

    #[test]
    fn picture_export_reports_original_microfilm_resolution() {
        let scan = inline_gray_image(600, 600, "18 0 0 18 0 0");
        let pdf = build_raw_pdf("", &[("/MediaBox [0 0 18 18]", &scan)]);
        let (event, output) = run_selection("microfilm", &pdf, "png", Some(&[1]), false);
        let png = output.unwrap();
        assert_eq!(png_size(&png), (300, 300));
        assert_eq!(
            event["result"]["report"]["dpiClamped"],
            json!({"requestedDpi":2400,"usedDpi":1200,"pageCount":1})
        );
    }

    #[test]
    fn incidental_picture_does_not_reduce_text_or_vector_resolution() {
        let with_text = |dpi, placement| {
            format!(
                "{} BT /F1 24 Tf 72 700 Td (A sharp printed heading) Tj ET",
                inline_gray_image(dpi, dpi, placement)
            )
        };
        let low = with_text(43, "72 0 0 72 72 72");
        let high = with_text(600, "72 0 0 72 72 72");
        let dict = "/MediaBox [0 0 612 792] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";
        let pdf = build_raw_pdf(
            "",
            &[
                (dict, &low),
                (dict, "0 0 1 rg 72 600 3 100 re f"),
                (dict, &high),
            ],
        );
        assert_eq!(png_size(&png_pages(&pdf, &[1], false)[0]), (2550, 3300));
        assert_eq!(png_size(&png_pages(&pdf, &[2], false)[0]), (2550, 3300));
        assert_eq!(png_size(&png_pages(&pdf, &[3], false)[0]), (5100, 6600));
        // Existing fixed print default, independent of low- or high-DPI pictures.
        for n in [1, 2, 3] {
            assert_eq!(png_size(&png_pages(&pdf, &[n], true)[0]), (1530, 1980));
        }
    }

    #[test]
    fn a_print_job_names_its_resolution_and_a_large_sheet_stays_inside_the_limit() {
        let pdf = build_raw_pdf(
            "",
            &[
                ("/MediaBox [0 0 595 842]", ""),
                ("/MediaBox [0 0 2384 3370]", ""),
            ],
        );
        let at = |page: u32, dpi: u32| {
            let options = json!({
                "source": "pdf", "format": "png", "desktop": true, "print": true,
                "printDpi": dpi, "pageNumbers": [page],
            });
            let (event, output) = run_options(&format!("named-dpi-{page}-{dpi}"), &pdf, options);
            assert_eq!(event["type"], "result", "{event}");
            png_size(&output.unwrap())
        };
        assert_eq!(at(1, 300), (2480, 3509));
        assert_eq!(at(1, 600), (4959, 7017));
        // An A0 sheet at 600 dpi would have 558 million pixels.
        let (width, height) = at(2, 600);
        let pixels = u64::from(width) * u64::from(height);
        assert!(pixels <= PRINT_MAX_PIXELS, "{width} x {height}");
        assert!(pixels > PRINT_MAX_PIXELS * 9 / 10, "{width} x {height}");
    }

    fn inline_stencil(side: u32) -> String {
        format!(
            "q 72 0 0 72 0 0 cm BI /W {side} /H {side} /BPC 1 /IM true ID\n{} EI Q",
            "A".repeat((side.div_ceil(8) * side) as usize),
        )
    }

    #[test]
    fn a_one_bit_scan_keeps_all_its_pixels() {
        let (fine, fax) = (inline_stencil(400), inline_stencil(200));
        let dict = "/MediaBox [0 0 72 72]";
        let pdf = build_raw_pdf("", &[(dict, &fine), (dict, &fax), (dict, "")]);
        let pages = png_pages(&pdf, &[1, 2, 3], false);
        assert_eq!(png_size(&pages[0]), (400, 400));
        // Coarse scans keep the established resolution, and so do empty pages.
        assert_eq!(png_size(&pages[1]), (300, 300));
        assert_eq!(png_size(&pages[2]), (300, 300));
    }

    #[test]
    fn an_oversized_one_bit_scan_is_neither_enlarged_nor_reported_as_reduced() {
        let evidence = |scan| {
            Some(ExportPageDpi {
                source_dpi: None,
                picture_dpi: None,
                bilevel_scan_dpi: scan,
                full_page_scan_pixels: None,
                coverage: ExportPageCoverage::ScanOrUnknown,
            })
        };
        // 4956 x 7040 pixels on a page of as many points: 72 DPI.
        let at = |scan| {
            let requested = picture_resolution(None, evidence(scan), || false);
            let limited = resolution_for_pages(
                requested,
                &[(4956.0, 7040.0)],
                MAX_EDGE,
                EXPORT_STRIP_MAX_PIXELS,
            );
            keep_scan_pixels(evidence(scan), limited.unwrap())
        };
        assert_eq!(at(Some(72)), (72, None));
        // A scan finer than the limit really loses pixels, and any other page may.
        let (dpi, limit) = at(Some(400));
        assert!(dpi < 400 && limit.is_some());
        assert!(at(None).1.is_some());
    }

    #[test]
    fn full_scan_keeps_its_previous_resolution_in_a_mixed_selection() {
        let scan = inline_gray_image(850, 1100, "612 0 0 792 0 0");
        let small = format!(
            "{} 0 0 1 rg 72 600 3 100 re f",
            inline_gray_image(43, 43, "72 0 0 72 72 72")
        );
        let dict = "/MediaBox [0 0 612 792]";
        let pdf = build_raw_pdf("", &[(dict, &scan), (dict, &small), (dict, "")]);
        let solo = png_pages(&pdf, &[1], false);
        let mixed = png_pages(&pdf, &[1, 2, 3], false);
        assert_eq!(png_size(&solo[0]), (850, 1100));
        assert_eq!(
            mixed[0], solo[0],
            "a genuine scan must retain its old samples and encoding"
        );
        for image in &mixed[1..] {
            assert_eq!(png_size(image), (2550, 3300));
        }
    }

    #[test]
    fn tiled_and_cropped_scans_and_unknown_inline_clips_keep_legacy_resolution() {
        let tiled = format!(
            "{} {}",
            inline_gray_image(425, 1100, "306 0 0 792 0 0"),
            inline_gray_image(425, 1100, "306 0 0 792 306 0"),
        );
        let crop = inline_gray_image(850, 1100, "612 0 0 792 50 100");
        let clipped = format!(
            "q 72 72 72 72 re W n {} Q",
            inline_gray_image(365, 473, "612 0 0 792 0 0")
        );
        let pdf = build_raw_pdf(
            "",
            &[
                ("/MediaBox [0 0 612 792]", &tiled),
                ("/MediaBox [0 0 800 900] /CropBox [50 100 662 892]", &crop),
                ("/MediaBox [0 0 612 792]", &clipped),
                (
                    "/MediaBox [0 0 612 792]",
                    &format!("{clipped} 0 0 1 rg 72 600 3 100 re f"),
                ),
            ],
        );
        assert_eq!(png_size(&png_pages(&pdf, &[1], false)[0]), (850, 1100));
        assert_eq!(png_size(&png_pages(&pdf, &[2], false)[0]), (850, 1100));
        // A clipped inline image cannot be resolved by the existing XObject
        // coverage walk. Keep the previous result rather than upsample an
        // unknown genuine scan. The clipped XObject case below is measurable.
        assert_eq!(png_size(&png_pages(&pdf, &[3], false)[0]), (612, 792));
        assert_eq!(png_size(&png_pages(&pdf, &[4], false)[0]), (2550, 3300));
    }

    #[test]
    fn clipped_external_thumbnail_does_not_set_page_resolution() {
        let sample = "A".repeat(365 * 473);
        let image = format!("<< /Type /XObject /Subtype /Image /Width 365 /Height 473 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n{sample}\nendstream", sample.len());
        let pdf = build_raw_pdf_with_extras(
            "",
            &[(
                "/MediaBox [0 0 612 792] /Resources << /XObject << /Im 5 0 R >> >>",
                "q 72 72 72 72 re W n 612 0 0 792 0 0 cm /Im Do Q 0 0 1 rg 72 600 3 100 re f",
            )],
            &[image],
        );
        assert_eq!(png_size(&png_pages(&pdf, &[1], false)[0]), (2550, 3300));
    }

    #[test]
    fn mixed_clamped_pages_report_maximum_requested_and_minimum_used_in_any_order() {
        let mixed = format!(
            "{} 0 0 1 rg 200 10 1 30 re f",
            inline_gray_image(600, 600, "72 0 0 72 72 0"),
        );
        // Reverse physical page order rather than relying on the desktop
        // page-selection normalizer to retain [2, 1].
        let vector = ("/MediaBox [0 0 20000 72]", "0 0 1 rg 200 10 1 30 re f");
        let illustrated = ("/MediaBox [0 0 10000 72]", mixed.as_str());
        for pages in [[vector, illustrated], [illustrated, vector]] {
            let pdf = build_raw_pdf("", &pages);
            let (event, _) = run_selection("mixed-clamp-summary", &pdf, "png", None, false);
            assert_eq!(event["type"], "result", "{event}");
            assert_eq!(
                event["result"]["report"]["dpiClamped"],
                json!({"requestedDpi":600,"usedDpi":117,"pageCount":2}),
            );
        }
    }

    #[test]
    fn separate_pictures_keep_their_resolution_next_to_a_wide_page() {
        use std::io::{Cursor, Read};

        let pdf = build_raw_pdf(
            "",
            &[
                ("/MediaBox [0 0 72 72]", "0 0 1 rg 0 0 4 4 re f"),
                ("/MediaBox [0 0 9600 8]", "1 0 0 rg 0 0 4 4 re f"),
            ],
        );
        for format in ["png", "jpeg", "tiff", "zip"] {
            let pictures = |pages: &[u32]| {
                let (event, output) = run_selection("mixed-dpi", &pdf, format, Some(pages), false);
                assert_eq!(event["type"], "result", "{event}");
                let report = &event["result"]["report"];
                if pages.contains(&2) {
                    assert_eq!(
                        report["dpiClamped"],
                        json!({"requestedDpi": 300, "usedDpi": 245, "pageCount": 1})
                    );
                } else {
                    assert!(report.get("dpiClamped").is_none());
                }
                let bytes = output.unwrap();
                if format == "zip" {
                    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
                    (0..zip.len())
                        .map(|i| {
                            let mut entry = Vec::new();
                            zip.by_index(i).unwrap().read_to_end(&mut entry).unwrap();
                            entry
                        })
                        .collect::<Vec<_>>()
                } else {
                    report["files"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|f| {
                            let offset = f["offset"].as_u64().unwrap() as usize;
                            let len = f["length"].as_u64().unwrap() as usize;
                            bytes[offset..offset + len].to_vec()
                        })
                        .collect()
                }
            };
            let mixed = pictures(&[1, 2]);
            assert_eq!(mixed.len(), 2);
            assert!(
                mixed[0] == pictures(&[1])[0],
                "{format}: normal page changed"
            );
            assert!(mixed[1] == pictures(&[2])[0], "{format}: wide page changed");
        }
    }

    /// Page pictures larger than a cached range, so that cutting a page reads the file.
    fn picture_pages(count: usize) -> Vec<u8> {
        let pages: Vec<String> = (0..count)
            .map(|page| {
                format!(
                    "{} 0 0 1 rg {} 600 3 100 re f",
                    inline_gray_image(600, 600, "144 0 0 144 0 0"),
                    page * 10,
                )
            })
            .collect();
        let pages: Vec<_> = pages
            .iter()
            .map(|page| ("/MediaBox [0 0 144 792]", page.as_str()))
            .collect();
        build_raw_pdf("", &pages)
    }

    #[test]
    fn pages_are_cut_from_the_file_together_so_that_they_can_be_drawn_at_once() {
        use std::{cell::RefCell, io};

        #[derive(Clone, Copy, PartialEq)]
        enum Event {
            Read,
            Page(u32),
        }
        struct Watch {
            pdf: Vec<u8>,
            workers: usize,
            events: RefCell<Vec<Event>>,
        }
        impl evb_native_support::job::Host for Watch {
            fn input_len(&self, _: usize) -> io::Result<u64> {
                Ok(self.pdf.len() as u64)
            }
            fn read_at(&self, _: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
                self.events.borrow_mut().push(Event::Read);
                let at = offset as usize;
                buffer.copy_from_slice(&self.pdf[at..at + buffer.len()]);
                Ok(())
            }
            fn create(&self, _: &str) -> io::Result<Box<dyn io::Write + '_>> {
                Ok(Box::new(io::sink()))
            }
            fn scratch(&self, _: &str) -> io::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn scratch_len(&self, _: &str) -> io::Result<Option<u64>> {
                Ok(None)
            }
            fn read_scratch_at(&self, _: &str, _: u64, _: &mut [u8]) -> io::Result<()> {
                Err(io::ErrorKind::NotFound.into())
            }
            fn rename(&self, _: &str, _: &str) -> io::Result<()> {
                Ok(())
            }
            fn remove(&self, _: &str) -> io::Result<()> {
                Ok(())
            }
            fn progress(&self, done: u32, _: u32) -> io::Result<()> {
                self.events.borrow_mut().push(Event::Page(done));
                Ok(())
            }
            fn workers(&self) -> usize {
                self.workers
            }
        }
        let options = serde_json::from_value(json!({"source": "pdf", "format": "png"})).unwrap();
        let reads_after_the_first_page = |workers| {
            let host = Watch {
                pdf: picture_pages(3),
                workers,
                events: RefCell::default(),
            };
            super::export(&host, &options).unwrap();
            let events = host.events.into_inner();
            let first = events.iter().position(|e| *e == Event::Page(1)).unwrap();
            events[first..].contains(&Event::Read)
        };
        assert!(reads_after_the_first_page(1));
        assert!(!reads_after_the_first_page(3));
    }

    #[test]
    fn pictures_are_the_same_with_one_worker_and_with_many() {
        let pdf = picture_pages(5);
        let dir = std::env::temp_dir().join(format!("evb-export-workers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("input.pdf");
        fs::write(&input, &pdf).unwrap();
        for format in ["png", "jpeg", "tiff", "multipage-tiff", "zip"] {
            let export = |cores: usize| {
                let scratch = dir.join(format!("{format}-{cores}"));
                let request = json!({
                    "inputs": [&input],
                    "scratch": &scratch,
                    "cores": cores,
                    "memoryMb": 4096,
                    "job": {"kind": "image-export", "options": {"source": "pdf", "format": format, "desktop": true}}
                });
                let event = serde_json::to_value(crate::run(
                    &serde_json::to_vec(&request).unwrap(),
                    &crate::Control::default(),
                    &|_, _| {},
                ))
                .unwrap();
                assert_eq!(event["type"], "result", "{event}");
                let result = &event["result"];
                let bytes = fs::read(scratch.join(result["output"].as_str().unwrap())).unwrap();
                (result["report"].clone(), bytes)
            };
            assert!(export(1) == export(4), "{format}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn print_geometry_user_unit_crop_rotation_and_banner() {
        let pdf = build_raw_pdf(
            "",
            &[
                // Page 1: UserUnit=2, 200x300 -> 400x600 pt, red top-left & blue bottom-right.
                (
                    "/MediaBox [0 0 200 300] /UserUnit 2",
                    "0.86 0.08 0.08 rg 10 220 60 60 re f 0.08 0.14 0.86 rg 130 20 60 60 re f",
                ),
                // Page 2: Negative MediaBox + inset CropBox + Rotate 90 -> 192x228 pt, blue top-left, off-crop black stripe excluded.
                (
                    "/MediaBox [-100 -50 200 250] /CropBox [-64 -14 164 178] /Rotate 90",
                    "0 0 0 rg -100 -50 32 300 re f 0.08 0.14 0.86 rg -64 -14 58 58 re f",
                ),
                // Page 3: Real /Rotate 90.0 on 240x120 -> 120x240 pt, red top-left & green bottom-right.
                (
                    "/MediaBox [0 0 240 120] /Rotate 90.0",
                    "0.86 0.08 0.08 rg 0 0 60 60 re f 0.08 0.72 0.14 rg 180 60 60 60 re f",
                ),
                // Page 4: Fractional CropBox [20.5 30.5 140.5 170.5] -> 120x140 pt, off-crop black stripe excluded.
                (
                    "/MediaBox [0 0 200 200] /CropBox [20.5 30.5 140.5 170.5]",
                    "0 0 0 rg 0 0 18 200 re f 0.08 0.72 0.14 rg 26 116 48 48 re f",
                ),
                // Page 5: Disjoint CropBox -> falls back to MediaBox 200x200 pt, green center.
                (
                    "/MediaBox [0 0 200 200] /CropBox [250 250 400 400]",
                    "0.08 0.72 0.14 rg 60 60 80 80 re f",
                ),
            ],
        );

        let (event, output) = run_print_job("geom", &pdf, "png");
        assert_eq!(event["type"], "result", "{event}");
        let output = output.unwrap();
        let report = &event["result"]["report"];
        assert_eq!(
            report["pageSizes"],
            json!([
                {"widthPts": 400.0, "heightPts": 600.0},
                {"widthPts": 192.0, "heightPts": 228.0},
                {"widthPts": 120.0, "heightPts": 240.0},
                {"widthPts": 120.0, "heightPts": 140.0},
                {"widthPts": 200.0, "heightPts": 200.0},
            ])
        );
        let files = report["files"].as_array().unwrap();
        assert_eq!(files.len(), 5);
        let decode_page = |idx: usize| {
            let off = files[idx]["offset"].as_u64().unwrap() as usize;
            let len = files[idx]["length"].as_u64().unwrap() as usize;
            let rgb = decode_png(
                &output[off..off + len],
                DecodeLimits {
                    max_pixels: 4_000_000,
                    max_dimension: 2_000,
                    max_compressed_bytes: 2_000_000,
                },
            )
            .unwrap()
            .rgb;
            (rgb.width(), rgb.height(), rgb.data().to_vec())
        };
        let sample = |img: &(usize, usize, Vec<u8>), fx: f64, fy: f64| {
            let x = ((img.0 as f64) * fx) as usize;
            let y = ((img.1 as f64) * fy) as usize;
            let i = (y * img.0 + x) * 3;
            [img.2[i], img.2[i + 1], img.2[i + 2]]
        };

        // Page 1: 1000x1500, red top-left, blue bottom-right.
        let p1 = decode_page(0);
        assert_eq!((p1.0, p1.1), (1000, 1500));
        let p1_tl = sample(&p1, 0.2, 0.16);
        assert!(
            p1_tl[0] > 170 && p1_tl[1] < 80 && p1_tl[2] < 80,
            "{p1_tl:?}"
        );
        let p1_br = sample(&p1, 0.8, 0.84);
        assert!(
            p1_br[2] > 170 && p1_br[0] < 80 && p1_br[1] < 90,
            "{p1_br:?}"
        );

        // Page 2: 480x570, blue top-left.
        let p2 = decode_page(1);
        assert_eq!((p2.0, p2.1), (480, 570));
        let p2_tl = sample(&p2, 0.14, 0.12);
        assert!(
            p2_tl[2] > 170 && p2_tl[0] < 80 && p2_tl[1] < 90,
            "{p2_tl:?}"
        );

        // Page 3: 300x600, red top-left & green bottom-right.
        let p3 = decode_page(2);
        assert_eq!((p3.0, p3.1), (300, 600));
        let p3_tl = sample(&p3, 0.2, 0.12);
        assert!(
            p3_tl[0] > 170 && p3_tl[1] < 80 && p3_tl[2] < 80,
            "{p3_tl:?}"
        );
        let p3_br = sample(&p3, 0.8, 0.88);
        assert!(
            p3_br[1] > 140 && p3_br[0] < 80 && p3_br[2] < 80,
            "{p3_br:?}"
        );

        // Page 4: 300x350, green top-left, zero dark pixels on column 0.
        let p4 = decode_page(3);
        assert_eq!((p4.0, p4.1), (300, 350));
        let p4_tl = sample(&p4, 0.2, 0.2);
        assert!(
            p4_tl[1] > 140 && p4_tl[0] < 80 && p4_tl[2] < 80,
            "{p4_tl:?}"
        );
        let dark_col0 = (0..p4.1)
            .filter(|&y| {
                let i = y * p4.0 * 3;
                p4.2[i] < 120 && p4.2[i + 1] < 120 && p4.2[i + 2] < 120
            })
            .count();
        assert_eq!(dark_col0, 0);

        // Page 5: 500x500, green center.
        let p5 = decode_page(4);
        assert_eq!((p5.0, p5.1), (500, 500));
        let p5_c = sample(&p5, 0.5, 0.5);
        assert!(p5_c[1] > 140 && p5_c[0] < 80 && p5_c[2] < 80, "{p5_c:?}");

        // Inherited /Rotate 90 overridden by leaf Real /Rotate 0.0 -> landscape 200x100 pt.
        let inherited = build_raw_pdf(
            "/Rotate 90",
            &[(
                "/MediaBox [0 0 200 100] /Rotate 0.0",
                "0.86 0.08 0.08 rg 10 50 50 40 re f",
            )],
        );
        let (inh_event, _) = run_print_job("inh-rot", &inherited, "jpeg");
        assert_eq!(inh_event["type"], "result", "{inh_event}");
        assert_eq!(
            inh_event["result"]["report"]["pageSizes"],
            json!([{"widthPts": 200.0, "heightPts": 100.0}])
        );

        // Wide banner (8200x10 at UserUnit=2 -> 41,000x50 px at 180 DPI) succeeds within 65,535 px / 64 MP.
        let banner = build_raw_pdf(
            "",
            &[(
                "/MediaBox [0 0 8200 10] /UserUnit 2",
                "0.08 0.72 0.14 rg 0 0 8200 10 re f",
            )],
        );
        let (banner_event, banner_out) = run_print_job("banner", &banner, "jpeg");
        assert_eq!(banner_event["type"], "result", "{banner_event}");
        assert_eq!(
            banner_event["result"]["report"]["pageSizes"],
            json!([{"widthPts": 16400.0, "heightPts": 20.0}])
        );
        let banner_jpeg = banner_out.unwrap();
        assert_eq!(&banner_jpeg[0..2], &[0xff, 0xd8]);
    }

    #[test]
    fn print_limits_apply_to_selected_sheets_in_a_long_document() {
        let mut pages = vec![("/MediaBox [0 0 72 72]", ""); 149];
        pages.push(("/MediaBox [0 0 96 132]", ""));
        let book = build_raw_pdf("", &pages);
        let (event, output) = run_print_selection("last-sheet", &book, "png", Some(&[150]));
        assert_eq!(event["type"], "result", "{event}");
        assert_eq!(
            event["result"]["report"]["pageSizes"],
            json!([{"widthPts": 96.0, "heightPts": 132.0}])
        );
        assert!(output.unwrap().starts_with(b"\x89PNG"));

        let too_many: Vec<_> = (50..=150).collect();
        let (event, _) = run_print_selection("long-selection", &book, "png", Some(&too_many));
        assert_eq!(event["code"], "too-large", "{event}");
    }

    #[test]
    fn twenty_one_a4_sheets_exceed_one_job_but_the_last_sheet_fits() {
        let book = build_raw_pdf("", &[("/MediaBox [0 0 595.28 841.89]", ""); 21]);
        let (event, _) = run_print_job("all-a4", &book, "png");
        assert_eq!(event["code"], "too-large", "{event}");
        let (event, _) = run_print_selection("last-a4", &book, "png", Some(&[21]));
        assert_eq!(event["type"], "result", "{event}");
        assert_eq!(
            event["result"]["report"]["files"].as_array().unwrap().len(),
            1
        );
    }

    #[test]
    fn a_large_gdi_sheet_keeps_its_paper_size_at_a_bounded_raster_resolution() {
        // The 3840x3200 pt sheet exceeds 64 MP at 180 DPI. Select it by physical
        // page number, as GDI does, from a document with an ordinary first sheet.
        let pdf = build_raw_pdf(
            "",
            &[
                ("/MediaBox [0 0 72 72]", ""),
                ("/MediaBox [0 0 3840 3200]", "0 0 1 rg 0 0 24 24 re f"),
            ],
        );
        let (event, output) = run_print_selection("single-gdi-sheet", &pdf, "png", Some(&[2]));
        assert_eq!(event["type"], "result", "{event}");
        let report = &event["result"]["report"];
        assert_eq!(
            report["pageSizes"],
            json!([{"widthPts":3840.0,"heightPts":3200.0}])
        );
        assert_eq!(
            report["dpiClamped"],
            json!({"requestedDpi":180,"usedDpi":164,"pageCount":1})
        );
        let png = output.unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let dimension = |i| u32::from_be_bytes(png[i..i + 4].try_into().unwrap());
        assert_eq!((dimension(16), dimension(20)), (8747, 7289));
        assert_eq!(report["files"].as_array().unwrap().len(), 1);
        assert_eq!(report["files"][0]["offset"], 0);
        assert_eq!(report["files"][0]["length"], png.len());
        // The blue page mark remains in the correct physical corner. Decode
        // rows rather than allocate another 64 MP raster solely for this test.
        let mut reader = png::Decoder::new(std::io::Cursor::new(&png))
            .read_info()
            .unwrap();
        let density = reader.info().pixel_dims.unwrap();
        assert_eq!((density.xppu, density.yppu), (6457, 6457));
        assert_eq!(density.unit, png::Unit::Meter);
        let mut y = 0;
        while let Some(row) = reader.next_row().unwrap() {
            let pixel = &row.data()[30 * 3..31 * 3];
            if y == 10 {
                assert_eq!(pixel, &[255, 255, 255]);
            } else if y == 7260 {
                assert_eq!(pixel, &[0, 0, 255]);
            }
            y += 1;
        }
        assert_eq!(y, 7289);
    }

    #[test]
    fn oversized_print_fallback_refusals_are_preserved() {
        let pdf = build_raw_pdf(
            "",
            &[
                ("/MediaBox [0 0 72 72]", ""),
                ("/MediaBox [0 0 3840 3200]", ""),
            ],
        );
        // Stable's whole-book JPEG fallback, selected JPEG requests, whole-book
        // PNG, multiple explicitly selected PNG sheets, and non-desktop requests
        // retain the original refusal behavior.
        for (format, selection, desktop) in [
            ("jpeg", None, true),
            ("jpeg", Some(&[2u32][..]), true),
            ("png", None, true),
            ("png", Some(&[1u32, 2][..]), true),
            ("png", Some(&[2u32][..]), false),
        ] {
            let (event, output) =
                run_selection_on_host("over-limit-print", &pdf, format, selection, true, desktop);
            assert_eq!(event["code"], "too-large", "{event}");
            assert!(output.is_none());
        }
    }

    #[test]
    fn single_gdi_sheet_preserves_normal_dpi_and_can_reduce_an_overwide_sheet() {
        // An over-pixel-limit sheet exercises area clamping above; this cheap
        // strip fixture exercises edge clamping and /UserUnit + rotation.
        let pdf = build_raw_pdf(
            "",
            &[
                ("/MediaBox [0 0 72 96]", ""),
                ("/MediaBox [0 0 13200 10] /UserUnit 2 /Rotate 90", ""),
            ],
        );
        for (page, points, dims, limit) in [
            (1, (72.0, 96.0), (180, 240), None),
            (2, (20.0, 26400.0), (50, 65267), Some(178)),
        ] {
            let (event, output) = run_print_selection("gdi-edge", &pdf, "png", Some(&[page]));
            assert_eq!(event["type"], "result", "{event}");
            let report = &event["result"]["report"];
            assert_eq!(
                report["pageSizes"],
                json!([{"widthPts":points.0,"heightPts":points.1}])
            );
            match limit {
                None => assert!(report.get("dpiClamped").is_none()),
                Some(dpi) => assert_eq!(
                    report["dpiClamped"],
                    json!({"requestedDpi":180,"usedDpi":dpi,"pageCount":1})
                ),
            }
            let png = output.unwrap();
            let dimension = |i| u32::from_be_bytes(png[i..i + 4].try_into().unwrap());
            assert_eq!((dimension(16), dimension(20)), dims);
        }
    }

    #[test]
    fn print_refuses_oversized_edge_pixels_total_and_page_count() {
        // 1. Edge > 65,535 px (13,200x10 at UserUnit=2 -> 66,000x50 px)
        let wide = build_raw_pdf("", &[("/MediaBox [0 0 13200 10] /UserUnit 2", "")]);
        let (ev, _) = run_print_job("refuse-edge", &wide, "jpeg");
        assert_eq!(ev["type"], "error", "{ev}");
        assert_eq!(ev["code"], "too-large", "{ev}");

        // 2. Single page > 64 MP (2500x2500 at UserUnit=2 -> 12,500x12,500 px)
        let huge = build_raw_pdf("", &[("/MediaBox [0 0 2500 2500] /UserUnit 2", "")]);
        let (ev, _) = run_print_job("refuse-page-mp", &huge, "jpeg");
        assert_eq!(ev["type"], "error", "{ev}");
        assert_eq!(ev["code"], "too-large", "{ev}");

        // 3. Multi-page total > 64 MP (10 pages of 1200x1200 -> 90 MP)
        let many_mp_pages = vec![("/MediaBox [0 0 1200 1200]", ""); 10];
        let many_mp = build_raw_pdf("", &many_mp_pages);
        let (ev, _) = run_print_job("refuse-total-mp", &many_mp, "jpeg");
        assert_eq!(ev["type"], "error", "{ev}");
        assert_eq!(ev["code"], "too-large", "{ev}");

        // 4. Page count > 100 (101 pages)
        let many_pages = vec![("/MediaBox [0 0 72 72]", ""); 101];
        let over_pages = build_raw_pdf("", &many_pages);
        let (ev, _) = run_print_job("refuse-pages", &over_pages, "jpeg");
        assert_eq!(ev["type"], "error", "{ev}");
        assert_eq!(ev["code"], "too-large", "{ev}");
    }

    #[test]
    fn a0_exports_at_full_300_dpi_in_strips_and_extreme_banner_reports_dpi_clamp() {
        // 1. A0 page (2384 x 3370 pt) exports at full 300 DPI (9934 x 14042 px) with no silent DPI drop.
        let (dpi, clamped) = resolution_for_pages(
            Some(300),
            &[(2384.0, 3370.0)],
            MAX_EDGE,
            EXPORT_STRIP_MAX_PIXELS,
        )
        .unwrap();
        assert_eq!(dpi, 300);
        assert_eq!(clamped, None);

        let a0 = build_raw_pdf("", &[("/MediaBox [0 0 2384 3370]", "")]);
        let dir = std::env::temp_dir().join(format!("evb-export-a0-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("a0.pdf");
        std::fs::write(&pdf_path, &a0).unwrap();
        let scratch = dir.join("scratch");
        let req = json!({
            "inputs": [pdf_path],
            "scratch": scratch,
            "job": { "kind": "image-export", "options": { "source": "pdf", "format": "png", "desktop": true, "pageNumbers": [1] } }
        });
        let ev = serde_json::to_value(crate::run(
            &serde_json::to_vec(&req).unwrap(),
            &crate::Control::default(),
            &|_, _| {},
        ))
        .unwrap();
        assert_eq!(ev["type"], "result", "{ev}");
        assert!(ev["result"]["report"].get("dpiClamped").is_none(), "{ev}");
        let png_bytes =
            std::fs::read(scratch.join(ev["result"]["output"].as_str().unwrap())).unwrap();
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let w = u32::from_be_bytes(png_bytes[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(png_bytes[20..24].try_into().unwrap());
        assert_eq!((w, h), (9934, 14042));
        let _ = std::fs::remove_dir_all(&dir);

        // 2. Extreme 20,000 pt banner still lowers DPI to fit MAX_EDGE and reports dpiClamped.
        let (banner_dpi, banner_clamped) = resolution_for_pages(
            Some(300),
            &[(20_000.0, 72.0)],
            MAX_EDGE,
            EXPORT_STRIP_MAX_PIXELS,
        )
        .unwrap();
        assert!(banner_dpi < 300);
        assert_eq!(
            banner_clamped,
            Some(ExportDpiLimit {
                requested_dpi: 300,
                used_dpi: banner_dpi,
                page_count: 1,
            })
        );

        // 3. Hostile giant page where even 1 DPI exceeds MAX_EDGE is clearly refused.
        let err = resolution_for_pages(
            Some(300),
            &[(10_000_000.0, 10_000_000.0)],
            MAX_EDGE,
            EXPORT_STRIP_MAX_PIXELS,
        )
        .unwrap_err();
        assert!(err.to_string().contains("export raster limit"), "{err}");
    }

    #[test]
    fn gdi_sheet_group_draws_600_dpi_a4_sheets_and_clamps_each_sheet_alone() {
        // Two A4 sheets at 600 dpi are ~69.6 MP combined (> 64 MP total),
        // plus one A0 sheet whose single-page 600 dpi raster must clamp alone
        // without lowering the A4 sheets.
        let pdf = build_raw_pdf(
            "",
            &[
                ("/MediaBox [0 0 595 842]", "0 0 0 rg 72 72 100 100 re f"),
                ("/MediaBox [0 0 2384 3370]", "0 0 1 rg 72 72 100 100 re f"),
                ("/MediaBox [0 0 595 842]", "1 0 0 rg 72 72 100 100 re f"),
            ],
        );
        let dir = std::env::temp_dir().join(format!("evb-print-gdi-group-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("mixed.pdf");
        fs::write(&pdf_path, &pdf).unwrap();
        let scratch = dir.join("scratch");
        let req = json!({
            "inputs": [pdf_path],
            "scratch": scratch,
            "cores": 4,
            "memoryMb": 4096,
            "job": {
                "kind": "image-export",
                "options": {
                    "source": "pdf",
                    "format": "png",
                    "desktop": true,
                    "print": true,
                    "printDpi": 600,
                    "pageNumbers": [1, 2, 3],
                }
            }
        });
        let ev = serde_json::to_value(crate::run(
            &serde_json::to_vec(&req).unwrap(),
            &crate::Control::default(),
            &|_, _| {},
        ))
        .unwrap();
        assert_eq!(ev["type"], "result", "{ev}");
        let report = &ev["result"]["report"];
        assert_eq!(report["dpiClamped"]["pageCount"], 1, "{report}");
        assert_eq!(report["dpiClamped"]["requestedDpi"], 600, "{report}");
        let files = report["files"].as_array().unwrap();
        assert_eq!(files.len(), 3);
        let stream = fs::read(scratch.join(ev["result"]["output"].as_str().unwrap())).unwrap();
        let dims: Vec<(u32, u32)> = files
            .iter()
            .map(|part| {
                let start = part["offset"].as_u64().unwrap() as usize;
                let len = part["length"].as_u64().unwrap() as usize;
                let png = &stream[start..start + len];
                assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
                let w = u32::from_be_bytes(png[16..20].try_into().unwrap());
                let h = u32::from_be_bytes(png[20..24].try_into().unwrap());
                (w, h)
            })
            .collect();
        // Sheets 1 and 3 keep full 600 dpi (~4958 x 7017); sheet 2 clamps alone.
        assert_eq!(dims[0], dims[2]);
        assert!(dims[0].0 >= 4950 && dims[0].1 >= 7010, "{dims:?}");
        assert!(dims[1].0.max(dims[1].1) <= 10_000, "{dims:?}");
        assert!(u64::from(dims[1].0) * u64::from(dims[1].1) <= PRINT_MAX_PIXELS);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_strips_stops_between_strips_when_cancelled() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let pdf = build_raw_pdf(
            "",
            &[("/MediaBox [0 0 595 842]", "0 0 0 rg 72 72 100 100 re f")],
        );
        let mut session =
            ViewerSourceSession::persistent(pdf.as_slice(), pdf.len() as u64).unwrap();
        let slice = super::page_slice(
            &mut session,
            1,
            super::Intent::Print,
            evb_pdf_tile::MAX_PDF_BYTES,
        )
        .unwrap();
        let page = Page {
            picture_bytes: 512 << 20,
            view: PdfRect {
                x1: 0.0,
                y1: 0.0,
                x2: 595.0,
                y2: 842.0,
            },
            unit: 1.0,
            rotation: 0,
            exact_pixels: None,
        };
        let cancelled = AtomicBool::new(false);
        let mut strips = 0usize;
        let err = page
            .render_strips(
                600,
                super::PRINT_MAX_EDGE,
                PRINT_MAX_PIXELS,
                slice,
                Some(&cancelled),
                |_| {
                    strips += 1;
                    cancelled.store(true, Ordering::Relaxed);
                    Ok(())
                },
            )
            .err()
            .expect("expected interrupted error");
        assert_eq!(
            err.downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind),
            Some(std::io::ErrorKind::Interrupted)
        );
        assert_eq!(
            strips, 1,
            "600 dpi A4 spans multiple strips and must stop after the first strip once cancelled"
        );
    }

    #[test]
    fn full_page_scan_export_keeps_exact_grid_and_bilevel_g4() {
        let bilevel_xobject = |width: u32, height: u32, bitmap: &[u8]| -> String {
            let mut hex = String::with_capacity(bitmap.len() * 2 + 1);
            for &b in bitmap {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{b:02x}");
            }
            hex.push('>');
            format!(
                "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{hex}\nendstream",
                hex.len()
            )
        };

        // 1. 1-bit scan scaled by Combine's matchImagePageWidths (200.0551 DPI):
        //    rounding to 200 DPI previously dropped row 1815, shifted rows 1816..2338 up by one,
        //    and left gray 164 pixels on row 2338 (which also prevented 1-bit G4 TIFF output).
        let (w, h) = (64u32, 2339u32);
        let stride = (w / 8) as usize;
        let mut bitmap = vec![0xffu8; stride * h as usize];
        let set_black = |buf: &mut [u8], x: u32, y: u32| {
            buf[y as usize * stride + (x / 8) as usize] &= !(0x80u8 >> (x % 8));
        };
        for &(x, y) in &[
            (1, 0),
            (7, 1814),
            (15, 1815),
            (23, 1816),
            (31, 2337),
            (39, 2338),
        ] {
            set_black(&mut bitmap, x, y);
        }
        let scale = 595.276 / 595.44;
        let w_pts = (f64::from(w) * 72.0 / 200.0) * scale;
        let h_pts = (f64::from(h) * 72.0 / 200.0) * scale;
        let dict = format!(
            "/MediaBox [0 0 {w_pts:.4} {h_pts:.4}] /Resources << /XObject << /Im 5 0 R >> >>"
        );
        let content = format!("q {w_pts:.4} 0 0 {h_pts:.4} 0 0 cm /Im Do Q");
        let pdf =
            build_raw_pdf_with_extras("", &[(&dict, &content)], &[bilevel_xobject(w, h, &bitmap)]);

        // PNG preserves every row, including row 1815 and the bottom row 2338, with pure 0/255 pixels.
        let png = png_pages(&pdf, &[1], false).pop().unwrap();
        let decoded = decode_png(
            png.as_slice(),
            DecodeLimits {
                max_pixels: 1_000_000,
                max_dimension: 4_000,
                max_compressed_bytes: 1_000_000,
            },
        )
        .unwrap()
        .rgb;
        assert_eq!((decoded.width() as u32, decoded.height() as u32), (w, h));
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) as usize * 3;
                let expected = if (bitmap[y as usize * stride + (x / 8) as usize]
                    & (0x80u8 >> (x % 8)))
                    == 0
                {
                    0
                } else {
                    255
                };
                assert_eq!(
                    &decoded.data()[i..i + 3],
                    &[expected, expected, expected],
                    "png mismatch at ({x}, {y})"
                );
            }
        }

        // TIFF preserves exact pixels AND encodes as 1-bit CCITT Group 4 (compression=4, bpc=1).
        let (event, output) = run_selection("exact-bilevel-tiff", &pdf, "tiff", Some(&[1]), false);
        assert_eq!(event["type"], "result", "{event}");
        let tiff = output.unwrap();
        let word = |at: usize| u16::from_be_bytes(tiff[at..at + 2].try_into().unwrap());
        let long = |at: usize| u32::from_be_bytes(tiff[at..at + 4].try_into().unwrap());
        let dir = long(4) as usize;
        let count = word(dir) as usize;
        let mut tags = std::collections::HashMap::new();
        for i in 0..count {
            let at = dir + 2 + 12 * i;
            tags.insert(word(at), at);
        }
        assert_eq!(long(tags[&256] + 8), w);
        assert_eq!(long(tags[&257] + 8), h);
        assert_eq!(word(tags[&258] + 8), 1); // BitsPerSample = 1
        assert_eq!(word(tags[&259] + 8), 4); // Compression = CCITT Group 4
        assert_eq!(word(tags[&262] + 8), 0); // Photometric = WhiteIsZero

        // 2. Native unscaled 1654x16 at 200 DPI (595.44 * 200 / 72 = 1654.0000000000002)
        //    must stay 1654 px wide rather than rounding up to 1655.
        let wide_bitmap = vec![0xffu8; (1654usize.div_ceil(8)) * 16];
        let wide_pdf = build_raw_pdf_with_extras(
            "",
            &[(
                "/MediaBox [0 0 595.44 5.76] /Resources << /XObject << /Im 5 0 R >> >>",
                "q 595.44 0 0 5.76 0 0 cm /Im Do Q",
            )],
            &[bilevel_xobject(1654, 16, &wide_bitmap)],
        );
        assert_eq!(png_size(&png_pages(&wide_pdf, &[1], false)[0]), (1654, 16));

        // 3. /Rotate 90 full-page scan keeps swapped exact dimensions without dropping row 1815.
        let mut rot_bitmap = vec![0xffu8; (2339usize.div_ceil(8)) * 64];
        let rot_stride = 2339usize.div_ceil(8);
        // PDF X = 1815 maps to output Y = 1815 under /Rotate 90.
        rot_bitmap[10 * rot_stride + 1815 / 8] &= !(0x80u8 >> (1815 % 8));
        let rot_dict = format!(
            "/MediaBox [0 0 {h_pts:.4} {w_pts:.4}] /Rotate 90 /Resources << /XObject << /Im 5 0 R >> >>"
        );
        let rot_content = format!("q {h_pts:.4} 0 0 {w_pts:.4} 0 0 cm /Im Do Q");
        let rot_pdf = build_raw_pdf_with_extras(
            "",
            &[(&rot_dict, &rot_content)],
            &[bilevel_xobject(2339, 64, &rot_bitmap)],
        );
        let rot_png = png_pages(&rot_pdf, &[1], false).pop().unwrap();
        let rot_decoded = decode_png(
            rot_png.as_slice(),
            DecodeLimits {
                max_pixels: 1_000_000,
                max_dimension: 4_000,
                max_compressed_bytes: 1_000_000,
            },
        )
        .unwrap()
        .rgb;
        assert_eq!(
            (rot_decoded.width() as u32, rot_decoded.height() as u32),
            (64, 2339)
        );
        // Under /Rotate 90 (CW), image pixel (x=1815, y=10) maps to output (x=63-10=53, y=1815).
        for y in 1814..=1816u32 {
            for x in 0..64u32 {
                let i = (y * 64 + x) as usize * 3;
                let expected = if (x, y) == (53, 1815) { 0 } else { 255 };
                assert_eq!(
                    &rot_decoded.data()[i..i + 3],
                    &[expected, expected, expected],
                    "rotated png mismatch at ({x}, {y})"
                );
            }
        }

        // 4. Anisotropic 200x100 DPI fax scan still resamples to square pixels (200x200).
        let fax_bitmap = vec![0xffu8; (200usize.div_ceil(8)) * 100];
        let fax_pdf = build_raw_pdf_with_extras(
            "",
            &[(
                "/MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >>",
                "q 72 0 0 72 0 0 cm /Im Do Q",
            )],
            &[bilevel_xobject(200, 100, &fax_bitmap)],
        );
        assert_eq!(png_size(&png_pages(&fax_pdf, &[1], false)[0]), (200, 200));
    }
}
