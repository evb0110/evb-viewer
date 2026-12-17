use super::{export_decoded, ExportOptions, ExportReport, RasterSize, Result};
use evb_native_support::job::Host;
use evb_pdf_page_ops::{job_source, page_slice, page_source_dpi};
use evb_pdf_reader::{
    page_geometry::{resolve_page_rotation, resolve_page_user_unit, resolve_page_view},
    pdf_source::viewer::{PageRead, ViewerSourceSession},
    types::{PageTreeResolver, PdfRect},
};
use evb_pdf_tile::{SinglePageSlice, TileBackground, MAX_TILE_PIXELS};

// The existing export ceiling (192 MiB RGB, less 64 KiB of rounding reserve).
const MAX_EDGE: u32 = 8190;

fn probes(count: usize) -> Vec<usize> {
    let n = count.min(8);
    (0..n)
        .map(|i| (i as f64 / (n - 1).max(1) as f64 * (count - 1) as f64).round() as usize)
        .collect()
}

fn resolution(detected: Option<u64>, longest: f64) -> u32 {
    let requested = detected.unwrap_or(300).clamp(72, 1200) as u32;
    let mut dpi = requested
        .min((MAX_EDGE as f64 * 72. / longest).floor() as u32)
        .max(1);
    while dpi > 1 && (longest * dpi as f64 / 72.).ceil() > MAX_EDGE as f64 {
        dpi -= 1;
    }
    dpi
}

struct Page {
    view: PdfRect,
    unit: f64,
    rotation: i64,
}

impl Page {
    fn size(&self, dpi: u32) -> RasterSize {
        let edge = |points: f64| (points * self.unit * dpi as f64 / 72.).ceil() as u32;
        let mut width = edge(self.view.width());
        let mut height = edge(self.view.height());
        if matches!(self.rotation, 90 | 270) {
            std::mem::swap(&mut width, &mut height);
        }
        RasterSize {
            width,
            height,
            dpi_x: dpi,
            dpi_y: dpi,
        }
    }

    fn render(&self, dpi: u32, slice: Vec<u8>) -> Result<(RasterSize, Vec<u8>)> {
        let size = self.size(dpi);
        if size.width.max(size.height) > MAX_EDGE {
            return Err("Image exceeds the export raster limit".into());
        }
        let bytes = size.bytes()?;
        let mut pdf = SinglePageSlice::open(slice)?;
        let s = self.unit * dpi as f64 / 72.;
        let PdfRect { x1, x2, y1, y2 } = self.view;
        let transform = match self.rotation {
            90 => [0., s, s, 0., -y1 * s, -x1 * s],
            180 => [-s, 0., 0., s, x2 * s, -y1 * s],
            270 => [0., -s, -s, 0., y2 * s, x2 * s],
            _ => [s, 0., 0., -s, -x1 * s, y2 * s],
        };
        let rows = MAX_TILE_PIXELS / size.width;
        if rows >= size.height {
            return Ok((
                size,
                pdf.render_tile(
                    size.width,
                    size.height,
                    TileBackground::OpaqueWhite,
                    transform,
                )?,
            ));
        }
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(bytes)?;
        for y in (0..size.height).step_by(rows as usize) {
            let mut matrix = transform;
            matrix[5] -= y as f64;
            let tile = pdf.render_tile(
                size.width,
                rows.min(size.height - y),
                TileBackground::OpaqueWhite,
                matrix,
            )?;
            rgba.extend_from_slice(&tile);
        }
        Ok((size, rgba))
    }
}

pub(super) fn export(host: &impl Host, options: &ExportOptions) -> Result<ExportReport> {
    let mut session = ViewerSourceSession::persistent(job_source(host, 0), host.input_len(0)?)?;
    let count = {
        let (source, _) = session.page(1, PageRead::Geometry)?;
        PageTreeResolver::new(&source)?.page_count()
    };
    let pages = options.pages(count)?;
    let mut geometry = std::collections::HashMap::new();
    let mut longest = 0f64;
    for &page in &pages {
        let (source, id) = session.page(page, PageRead::Geometry)?;
        let view = resolve_page_view(&source, id)?;
        let unit = resolve_page_user_unit(&source, id)?;
        let rotation = resolve_page_rotation(&source, id)?;
        longest = longest.max(view.width().max(view.height()) * unit);
        geometry.insert(
            page,
            Page {
                view,
                unit,
                rotation,
            },
        );
    }
    // Unmeasurable scans do not prevent export. Use 300 DPI when no probe succeeds.
    let detected = probes(pages.len())
        .into_iter()
        .filter_map(|i| page_source_dpi(&mut session, pages[i]).ok().flatten())
        .max();
    let dpi = resolution(detected, longest);
    export_decoded(host, options, &pages, |page| {
        let slice = page_slice(&mut session, page, true)?;
        session.finish_request();
        geometry[&page].render(dpi, slice)
    })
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
            view: PdfRect {
                x1: 0.,
                y1: 0.,
                x2: pages[0][0].as_f64().unwrap(),
                y2: pages[0][1].as_f64().unwrap(),
            },
            unit: 1.,
            rotation: 90,
        }
        .size(dpi);
        assert_eq!(
            sample["size"],
            serde_json::json!({"width":size.width,"height":size.height})
        );
    }
}
