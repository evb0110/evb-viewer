//! The slice's image cache must never change pixels: every case here renders
//! through the slice and through stock hayro 0.10.0 and compares them.

use hayro::hayro_interpret::{InterpreterSettings, RenderContent};
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::Affine;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::vello_cpu::{Pixmap, RenderContext, RenderSettings as VelloRenderSettings, Resources};

use super::{rasterizer_settings, SinglePageSlice, TileBackground, TileSession};

/// The tile renderer before it owned image decoding: stock hayro with a fresh cache.
fn stock_render(pdf: &[u8], w: u16, h: u16, bg: TileBackground, matrix: [f64; 6]) -> Vec<u8> {
    let pdf = Pdf::new(pdf.to_vec()).unwrap();
    let cache = hayro::RenderCache::new();
    let interpreter = InterpreterSettings {
        render_content: RenderContent::PAGE,
        ..InterpreterSettings::default()
    };
    let settings = hayro::RenderSettings {
        force_image_interpolation: false,
        aliasing_threshold: None,
        hinting: true,
        glyph_caching: false,
    };
    let mut ctx = RenderContext::new_with(
        w,
        h,
        VelloRenderSettings {
            num_threads: 0,
            ..VelloRenderSettings::default()
        },
    );
    hayro::render_into(
        &pdf.pages()[0],
        &cache,
        &interpreter,
        &settings,
        &mut ctx,
        Affine::new(matrix),
    );
    ctx.flush();
    let mut pixmap = Pixmap::new(w, h);
    ctx.render_with(&mut pixmap, &mut Resources::new(), rasterizer_settings(bg));
    pixmap.take_rgba8(match bg {
        TileBackground::Transparent => ImageAlphaType::Alpha,
        TileBackground::OpaqueWhite => ImageAlphaType::AlphaPremultiplied,
    })
}

/// Builds a PDF from numbered objects; the last object is the catalog.
fn build_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1,
            offsets.len()
        )
        .as_bytes(),
    );
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

/// One page drawing `content` with `resources`, after the given leading objects.
fn page_pdf(
    mut objects: Vec<Vec<u8>>,
    media: (f64, f64),
    resources: &str,
    content: &str,
) -> Vec<u8> {
    objects.push(stream("", content.as_bytes()));
    let contents = objects.len();
    let page = contents + 1;
    objects.push(
        format!(
            "<< /Type /Page /Parent {} 0 R /MediaBox [0 0 {} {}] /Resources << {resources} >> /Contents {contents} 0 R >>",
            page + 1,
            media.0,
            media.1
        )
        .into_bytes(),
    );
    objects.push(format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>").into_bytes());
    objects.push(format!("<< /Type /Catalog /Pages {} 0 R >>", page + 1).into_bytes());
    build_pdf(&objects)
}

/// A 1-bit "scanned text" bitmap: lines of word-like runs, MSB first.
fn bilevel_text_bitmap(width: usize, height: usize) -> Vec<u8> {
    let row_bytes = width.div_ceil(8);
    let mut data = vec![0xFF; row_bytes * height];
    let mut seed = 0x2545_f491_u32;
    for y in 0..height {
        let in_line = y % 36 >= 8 && y % 36 < 26;
        for x in 0..width {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let in_word = (x / 7 + y / 36) % 9 != 0;
            if in_line && in_word && seed % 5 < 3 {
                data[y * row_bytes + x / 8] &= !(0x80 >> (x % 8));
            }
        }
    }
    data
}

/// Renders a `cols x rows` tile grid of the page at `zoom` through `slice` and
/// stock hayro, asserting identical pixels for every tile.
fn assert_tiles_match_stock(
    slice: &mut SinglePageSlice,
    pdf: &[u8],
    media: (f64, f64),
    zoom: f64,
    grid: (u32, u32),
    bg: TileBackground,
) {
    let full_w = (media.0 * zoom).ceil() as u32;
    let full_h = (media.1 * zoom).ceil() as u32;
    let tile_w = full_w.div_ceil(grid.0);
    let tile_h = full_h.div_ceil(grid.1);
    for row in 0..grid.1 {
        for col in 0..grid.0 {
            let (x, y) = (col * tile_w, row * tile_h);
            let w = tile_w.min(full_w - x);
            let h = tile_h.min(full_h - y);
            let matrix = [
                zoom,
                0.0,
                0.0,
                -zoom,
                -f64::from(x),
                media.1 * zoom - f64::from(y),
            ];
            let ours = slice.render_tile(w, h, bg, matrix).unwrap();
            let stock = stock_render(pdf, w as u16, h as u16, bg, matrix);
            assert!(
                ours == stock,
                "zoom {zoom}, tile ({col}, {row}) differs from stock hayro"
            );
        }
    }
}

#[test]
fn scan_tiles_reuse_one_decode_and_one_resample_per_zoom() {
    let (width, height) = (960, 1280);
    let bitmap = bilevel_text_bitmap(width, height);
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&bitmap, 6);
    let media = (230.4, 307.2);
    let pdf = page_pdf(
        vec![stream(
            &format!(
                "/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode"
            ),
            &compressed,
        )],
        media,
        "/XObject << /Im 1 0 R >>",
        "q 230.4 0 0 307.2 0 0 cm /Im Do Q",
    );
    let mut slice = SinglePageSlice::open(pdf.clone()).unwrap();

    // Downscaled: 960 px drawn into 139 px, so hayro resamples before drawing.
    // The first tile decodes and draws the pixmap; the rest reuse the pixmap,
    // which replaces the decoded pixels.
    assert_tiles_match_stock(
        &mut slice,
        &pdf,
        media,
        0.6,
        (3, 3),
        TileBackground::OpaqueWhite,
    );
    assert_eq!(slice.image_cache_stats(), (139 * 185 * 4, 0, 1));

    // Another zoom decodes once more and keeps both pixmaps.
    assert_tiles_match_stock(
        &mut slice,
        &pdf,
        media,
        4.5,
        (4, 4),
        TileBackground::Transparent,
    );
    assert_eq!(
        slice.image_cache_stats(),
        ((139 * 185 + width * height) * 4, 0, 2)
    );
}

#[test]
fn a_new_source_in_the_session_is_never_served_the_previous_pixels() {
    // Same object numbers and image geometry, different pixels.
    let page = |gray: u8| {
        page_pdf(
            vec![stream(
                "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8",
                &vec![gray; 64 * 64],
            )],
            (64.0, 64.0),
            "/XObject << /Im 1 0 R >>",
            "q 64 0 0 64 0 0 cm /Im Do Q",
        )
    };
    let matrix: [f64; 6] = [0.5, 0.0, 0.0, -0.5, 0.0, 32.0];
    let mut session = TileSession::new();
    for gray in [0x20, 0xE0, 0x20] {
        let pdf = page(gray);
        let mut open = b"EVPT".to_vec();
        open.extend_from_slice(&1u32.to_le_bytes());
        open.extend_from_slice(&1u32.to_le_bytes());
        open.extend_from_slice(&pdf);
        session.handle_request(&open).unwrap();
        let mut render = b"EVPT".to_vec();
        render.extend_from_slice(&1u32.to_le_bytes());
        render.extend_from_slice(&2u32.to_le_bytes());
        for value in [32u32, 32, 1] {
            render.extend_from_slice(&value.to_le_bytes());
        }
        for value in matrix {
            render.extend_from_slice(&value.to_le_bytes());
        }
        let tile = session.handle_request(&render).unwrap();
        assert_eq!(&tile[..4], &[gray, gray, gray, 255]);
        assert_eq!(
            tile,
            stock_render(&pdf, 32, 32, TileBackground::OpaqueWhite, matrix)
        );
    }
}

#[test]
fn jpx_soft_mask_is_decoded_at_each_draw_size() {
    // A 128x128 grayscale checkerboard with 2x2 squares, encoded losslessly
    // with opj_compress -n 5. At 16x16 it decodes to a flat gray mask.
    let mask = include_bytes!("../tests/fixtures/checkerboard-mask.jp2");
    let image = "/Type /XObject /Subtype /Image /Width 128 /Height 128 /BitsPerComponent 8 /ColorSpace /DeviceGray";
    let pdf = page_pdf(
        vec![
            stream(&format!("{image} /SMask 2 0 R"), &[0; 128 * 128]),
            stream(&format!("{image} /Filter /JPXDecode"), mask),
        ],
        (144.0, 128.0),
        "/XObject << /Im 1 0 R >>",
        "q 16 0 0 16 128 0 cm /Im Do Q q 128 0 0 128 0 0 cm /Im Do Q",
    );
    let mut slice = SinglePageSlice::open(pdf.clone()).unwrap();
    let matrix = [1.0, 0.0, 0.0, -1.0, 0.0, 128.0];
    let bg = TileBackground::OpaqueWhite;
    let ours = slice.render_tile(144, 128, bg, matrix).unwrap();
    assert!(ours == stock_render(&pdf, 144, 128, bg, matrix));
}

#[test]
fn draw_dependent_decodes_are_not_reused() {
    // One gray image drawn plainly, then under an inverting transfer function,
    // then through two forms whose /CS0 names different color spaces.
    let image = stream(
        "/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8",
        &[0, 1, 1, 0],
    );
    let named = stream(
        "/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /CS0 /BitsPerComponent 8",
        &[0, 1, 1, 0],
    );
    let form = |cs: &str| {
        stream(
            &format!(
                "/Type /XObject /Subtype /Form /BBox [0 0 1 1] /Resources << /ColorSpace << /CS0 {cs} >> /XObject << /Im 2 0 R >> >>"
            ),
            b"q 1 0 0 1 0 0 cm /Im Do Q",
        )
    };
    let objects = vec![
        image,
        named,
        form("/DeviceGray"),
        form("[/Indexed /DeviceRGB 1 <FF000000FF00>]"),
        b"<< /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>".to_vec(),
    ];
    let pdf = page_pdf(
        objects,
        (40.0, 10.0),
        "/XObject << /Im 1 0 R /F1 3 0 R /F2 4 0 R >> /ExtGState << /Inv << /TR 5 0 R >> >>",
        "q 10 0 0 10 0 0 cm /Im Do Q q /Inv gs 10 0 0 10 10 0 cm /Im Do Q \
         q 10 0 0 10 20 0 cm /F1 Do Q q 10 0 0 10 30 0 cm /F2 Do Q",
    );
    let mut slice = SinglePageSlice::open(pdf.clone()).unwrap();
    let matrix = [4.0, 0.0, 0.0, -4.0, 0.0, 40.0];
    for _ in 0..2 {
        let ours = slice
            .render_tile(160, 40, TileBackground::OpaqueWhite, matrix)
            .unwrap();
        assert!(ours == stock_render(&pdf, 160, 40, TileBackground::OpaqueWhite, matrix));
    }
    assert_eq!(
        slice.image_cache_stats(),
        (0, 0, 0),
        "transfer functions disable reuse"
    );

    // `/TR /Identity` sets no transfer function, so the device-space image is
    // reused, and the named one is still decoded per draw.
    let pdf = String::from_utf8_lossy(&pdf).replace("/TR 5 0 R", "/TR /Identity");
    let pdf = rebuild_xref(pdf.as_bytes());
    let mut slice = SinglePageSlice::open(pdf.clone()).unwrap();
    for _ in 0..2 {
        let ours = slice
            .render_tile(160, 40, TileBackground::OpaqueWhite, matrix)
            .unwrap();
        assert!(ours == stock_render(&pdf, 160, 40, TileBackground::OpaqueWhite, matrix));
    }
    let (_, decoded, drawn) = slice.image_cache_stats();
    assert_eq!(
        (decoded, drawn),
        (0, 1),
        "only the device-space image is reused"
    );
}

/// Re-derives object offsets after an in-place text edit of a `build_pdf` file.
fn rebuild_xref(pdf: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(pdf);
    let body_end = text.find("xref\n").unwrap();
    let mut objects = Vec::new();
    let mut rest = &text["%PDF-1.7\n".len()..body_end];
    while let Some(start) = rest.find(" 0 obj\n") {
        let end = rest.find("\nendobj\n").unwrap();
        objects.push(rest.as_bytes()[start + " 0 obj\n".len()..end].to_vec());
        rest = &rest[end + "\nendobj\n".len()..];
    }
    build_pdf(&objects)
}

/// Images whose whole drawn pixmap exceeds the slice budget (above 16 MP) are
/// expanded only where a tile samples them, and drawn from a pixmap whose origin
/// is the crop corner. That changes nothing but the magnitude of the sample
/// coordinates the rasterizer computes and steps along a row in `f32`, so a
/// sample within a few `f32` steps of a source pixel boundary can land on the
/// other side of it. The tolerance is that and nothing more: every pixel must
/// equal, within one level per channel, the stock render of the same tile with
/// the page shifted by at most 1/256 device pixel in x and y. A wrong crop,
/// transform or color fails it. (Stock hayro shows the same effect between
/// tile grids: on a 35 MP 600 dpi bilevel page at 8.5x, moving the tile origin
/// by 512 px changes 0.10% of its pixels, while this path differs from stock on
/// 0.05%, all within that shift; 1/512 px does not cover that page.)
/// The budget is set to zero here so small repository pages take this path.
#[test]
fn tile_region_path_differs_from_stock_only_by_sample_rounding() {
    const SHIFT: f64 = 1.0 / 256.0;
    let root = {
        let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        while !dir.join("tests/fixtures/pdf-raster/crop.pdf").is_file() {
            assert!(dir.pop());
        }
        dir
    };
    for rel in [
        "native/pdf-page-ops/tests/fixtures/page-engine/fax-decimals.pdf",
        "tests/fixtures/electron/test-scanned.pdf",
        "tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf",
        "tests/fixtures/pdf-raster/complex49.pdf",
        "tests/fixtures/browser/rtl-ocr/sources/arabic.pdf",
        "native/pdf-page-ops/tests/fixtures/scan-raster-jpx/rgb-alpha.pdf",
        "native/scan-cleanup/tests/fixtures/source-raster/jbig2-softmask/input.pdf",
        "native/scan-cleanup/tests/fixtures/source-raster/softmask-down/input.pdf",
        "native/scan-cleanup/tests/fixtures/source-raster/down-uneven-interpolate/input.pdf",
        "native/scan-cleanup/tests/fixtures/source-raster/stencil-down-true/input.pdf",
    ] {
        let bytes = std::fs::read(root.join(rel)).unwrap();
        let pdf = Pdf::new(bytes.clone()).unwrap();
        let page = &pdf.pages()[0];
        let (page_w, page_h) = page.render_dimensions();
        let base = {
            use hayro::hayro_interpret::util::TransformExt;
            page.initial_transform(true).to_kurbo()
        };
        let mut slice = SinglePageSlice::open(bytes.clone()).unwrap();
        slice.set_image_budget(0);
        for (name, zoom, [a, b, c, d]) in [
            ("fit 0.37", 0.37, [1.0, 0.0, 0.0, 1.0]),
            ("1x", 1.0, [1.0, 0.0, 0.0, 1.0]),
            ("fractional 1.7", 1.7, [1.0, 0.0, 0.0, 1.0]),
            ("rotate 90", 0.83, [0.0, 1.0, -1.0, 0.0]),
            ("rotate 180", 1.3, [-1.0, 0.0, 0.0, -1.0]),
            ("shear", 0.9, [1.0, 0.0, 0.35, 1.0]),
            ("reflect", 1.15, [-1.0, 0.0, 0.0, 1.0]),
        ] {
            let area = f64::from(page_w) * f64::from(page_h) * zoom * zoom;
            let zoom = if area > 1.0e6 {
                zoom * (1.0e6 / area).sqrt()
            } else {
                zoom
            };
            let view = Affine::new([a, b, c, d, 0.0, 0.0]) * Affine::scale(zoom);
            let bounds = view.transform_rect_bbox(hayro::kurbo::Rect::new(
                0.0,
                0.0,
                f64::from(page_w),
                f64::from(page_h),
            ));
            let full = Affine::translate((-bounds.x0, -bounds.y0)) * view * base;
            let (full_w, full_h) = (bounds.width().ceil() as u32, bounds.height().ceil() as u32);
            let bg = TileBackground::OpaqueWhite;
            let (tile_w, tile_h) = (full_w.div_ceil(3), full_h.div_ceil(3));
            for row in 0..3 {
                for col in 0..3 {
                    let (x, y) = (col * tile_w, row * tile_h);
                    if x >= full_w || y >= full_h {
                        continue;
                    }
                    let (w, h) = (tile_w.min(full_w - x), tile_h.min(full_h - y));
                    let matrix = Affine::translate((-f64::from(x), -f64::from(y))) * full;
                    let ours = slice.render_tile(w, h, bg, matrix.as_coeffs()).unwrap();
                    let stock = stock_render(&bytes, w as u16, h as u16, bg, matrix.as_coeffs());
                    if ours == stock {
                        continue;
                    }
                    let shifted: Vec<Vec<u8>> = [-SHIFT, 0.0, SHIFT]
                        .into_iter()
                        .flat_map(|dy| [-SHIFT, 0.0, SHIFT].map(|dx| (dx, dy)))
                        .map(|(dx, dy)| {
                            let m = Affine::translate((dx, dy)) * matrix;
                            stock_render(&bytes, w as u16, h as u16, bg, m.as_coeffs())
                        })
                        .collect();
                    for (index, pixel) in ours.chunks_exact(4).enumerate() {
                        let i = index * 4;
                        let explained = shifted.iter().any(|alternative| {
                            pixel
                                .iter()
                                .zip(&alternative[i..i + 4])
                                .all(|(a, b)| a.abs_diff(*b) <= 1)
                        });
                        assert!(
                            explained,
                            "{rel} {name}: tile ({x}, {y}) pixel ({}, {}) is {pixel:?}, stock {:?}",
                            index as u32 % w,
                            index as u32 / w,
                            &stock[i..i + 4]
                        );
                    }
                }
            }
        }
    }
}
