use super::{export_decoded, ExportOptions, ExportPageSize, ExportReport, RasterSize, Result};
use evb_native_support::{job::Host, NativeError, NativeErrorCode};
use evb_pdf_page_ops::{job_source, page_slice, page_source_dpi};
use evb_pdf_reader::{
    page_geometry::{resolve_page_rotation, resolve_page_user_unit, resolve_page_view},
    pdf_source::viewer::{appearances::Intent, PageRead, ViewerSourceSession},
    types::{PageTreeResolver, PdfRect},
};
use evb_pdf_tile::{
    SinglePageSlice, TileBackground, MAX_TILE_HEIGHT, MAX_TILE_PIXELS, MAX_TILE_WIDTH,
};

// The existing export ceiling (192 MiB RGB, less 64 KiB of rounding reserve).
const MAX_EDGE: u32 = 8190;
// Print raster fallback policy: 180 physical DPI, JPEG u16 edge cap, 64 MP per page & job, 100 pages.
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
    fn physical_points(&self) -> (f64, f64) {
        let width = self.view.width() * self.unit;
        let height = self.view.height() * self.unit;
        if matches!(self.rotation, 90 | 270) {
            (height, width)
        } else {
            (width, height)
        }
    }

    fn size(&self, dpi: u32) -> Result<RasterSize> {
        let (width_pts, height_pts) = self.physical_points();
        let edge = |points: f64| -> Result<u32> {
            let scaled = (points * dpi as f64 / 72.).ceil();
            if !scaled.is_finite() || scaled <= 0. || scaled > u32::MAX as f64 {
                return Err(too_large("Image exceeds the export raster limit"));
            }
            Ok((scaled as u32).max(1))
        };
        Ok(RasterSize {
            width: edge(width_pts)?,
            height: edge(height_pts)?,
            dpi_x: dpi,
            dpi_y: dpi,
        })
    }

    fn render(&self, dpi: u32, max_edge: u32, slice: Vec<u8>) -> Result<(RasterSize, Vec<u8>)> {
        let size = self.size(dpi)?;
        if size.width.max(size.height) > max_edge {
            return Err(too_large("Image exceeds the export raster limit"));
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
        let tile_width = size.width.min(MAX_TILE_WIDTH);
        let tile_height = (MAX_TILE_PIXELS / tile_width).clamp(1, MAX_TILE_HEIGHT);
        if tile_width >= size.width && tile_height >= size.height {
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
        if tile_width >= size.width {
            let mut rgba = Vec::new();
            rgba.try_reserve_exact(bytes)?;
            for y in (0..size.height).step_by(tile_height as usize) {
                let mut matrix = transform;
                matrix[5] -= y as f64;
                let tile = pdf.render_tile(
                    size.width,
                    tile_height.min(size.height - y),
                    TileBackground::OpaqueWhite,
                    matrix,
                )?;
                rgba.extend_from_slice(&tile);
            }
            return Ok((size, rgba));
        }
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(bytes)?;
        rgba.resize(bytes, 0);
        let stride = size.width as usize * 4;
        for y in (0..size.height).step_by(tile_height as usize) {
            let th = tile_height.min(size.height - y);
            for x in (0..size.width).step_by(tile_width as usize) {
                let tw = tile_width.min(size.width - x);
                let mut matrix = transform;
                matrix[4] -= x as f64;
                matrix[5] -= y as f64;
                let tile = pdf.render_tile(tw, th, TileBackground::OpaqueWhite, matrix)?;
                let tile_stride = tw as usize * 4;
                for row in 0..th as usize {
                    let dst_offset = (y as usize + row) * stride + x as usize * 4;
                    let src_offset = row * tile_stride;
                    rgba[dst_offset..dst_offset + tile_stride]
                        .copy_from_slice(&tile[src_offset..src_offset + tile_stride]);
                }
            }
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
    let mut geometry = std::collections::HashMap::new();
    let mut longest = 0f64;
    let mut total_print_pixels = 0u64;
    let mut page_sizes = print.then(|| Vec::with_capacity(pages.len()));
    for &page in &pages {
        let (source, id) = session.page(page, PageRead::Geometry)?;
        let view = resolve_page_view(&source, id)?;
        let unit = resolve_page_user_unit(&source, id)?;
        let rotation = resolve_page_rotation(&source, id)?;
        let info = Page {
            view,
            unit,
            rotation,
        };
        if print {
            let size = info.size(PRINT_DPI)?;
            let page_pixels = u64::from(size.width) * u64::from(size.height);
            if size.width.max(size.height) > PRINT_MAX_EDGE || page_pixels > PRINT_MAX_PIXELS {
                return Err(too_large(format!(
                    "Printable page {page} raster ({}x{}) exceeds the print raster limit",
                    size.width, size.height
                )));
            }
            total_print_pixels = total_print_pixels.saturating_add(page_pixels);
            if total_print_pixels > PRINT_MAX_PIXELS {
                return Err(too_large(format!(
                    "Printable document total pixels exceed the {PRINT_MAX_PIXELS}-pixel print limit"
                )));
            }
            let (width_pts, height_pts) = info.physical_points();
            if let Some(sizes) = page_sizes.as_mut() {
                sizes.push(ExportPageSize {
                    width_pts,
                    height_pts,
                });
            }
        } else {
            longest = longest.max(view.width().max(view.height()) * unit);
        }
        geometry.insert(page, info);
    }
    let (dpi, max_edge, intent) = if print {
        (PRINT_DPI, PRINT_MAX_EDGE, Intent::Print)
    } else {
        // Unmeasurable scans do not prevent export. Use 300 DPI when no probe succeeds.
        let detected = probes(pages.len())
            .into_iter()
            .filter_map(|i| page_source_dpi(&mut session, pages[i]).ok().flatten())
            .max();
        (resolution(detected, longest), MAX_EDGE, Intent::Display)
    };
    let mut report = export_decoded(host, options, &pages, |page| {
        let slice = page_slice(&mut session, page, intent)?;
        session.finish_request();
        geometry[&page].render(dpi, max_edge, slice)
    })?;
    report.page_sizes = page_sizes;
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
            view: PdfRect {
                x1: 0.,
                y1: 0.,
                x2: pages[0][0].as_f64().unwrap(),
                y2: pages[0][1].as_f64().unwrap(),
            },
            unit: 1.,
            rotation: 90,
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
    use evb_raster_io::{decode_png, DecodeLimits};
    use serde_json::{json, Value};
    use std::fs;

    fn build_raw_pdf(pages_extra: &str, page_defs: &[(&str, &str)]) -> Vec<u8> {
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
        let dir = std::env::temp_dir().join(format!("evb-print-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("input.pdf");
        let scratch = dir.join("scratch");
        fs::write(&input, pdf_bytes).unwrap();
        let mut request = json!({
            "inputs": [&input],
            "scratch": &scratch,
            "job": {
                "kind": "image-export",
                "options": { "source": "pdf", "format": format, "desktop": true, "print": true }
            }
        });
        if let Some(pages) = pages {
            request["job"]["options"]["pageNumbers"] = json!(pages);
        }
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
}
