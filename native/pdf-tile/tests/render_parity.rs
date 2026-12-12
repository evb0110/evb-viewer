//! Pixel parity between the tile renderer and stock hayro 0.10.0 on repository pages.
//!
//! The tile renderer is hayro's renderer plus a per-slice image cache and
//! tile-region image expansion. Neither may change a pixel, so every tile here
//! must equal the stock render of the same tile byte for byte (tolerance 0).
//! The transforms cover zoom levels on both sides of hayro's resampling
//! threshold, quarter turns, shear and reflection, and every tile of a grid,
//! so the image crop is exercised at every edge and seam.

use std::path::PathBuf;

use evb_pdf_tile::{SinglePageSlice, TileBackground};
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{InterpreterSettings, RenderContent};
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::{Affine, Rect};
use hayro::vello_cpu::color::palette::css::{TRANSPARENT, WHITE};
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::vello_cpu::{
    Pixmap, RasterizerSettings, RenderContext, RenderSettings as VelloRenderSettings, Resources,
    TargetInit,
};

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !dir.join("tests/fixtures/pdf-raster/crop.pdf").is_file() {
        assert!(dir.pop(), "repository root not found");
    }
    dir
}

/// The tile renderer before this crate owned image decoding.
fn stock_render(pdf: &Pdf, w: u32, h: u32, bg: TileBackground, matrix: Affine) -> Vec<u8> {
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
    let (w, h) = (w as u16, h as u16);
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
        matrix,
    );
    ctx.flush();
    let mut pixmap = Pixmap::new(w, h);
    let clear = match bg {
        TileBackground::Transparent => TRANSPARENT,
        TileBackground::OpaqueWhite => WHITE,
    };
    ctx.render_with(
        &mut pixmap,
        &mut Resources::new(),
        RasterizerSettings {
            target_init: TargetInit::Clear(clear),
            ..RasterizerSettings::default()
        },
    );
    pixmap.take_rgba8(match bg {
        TileBackground::Transparent => ImageAlphaType::Alpha,
        TileBackground::OpaqueWhite => ImageAlphaType::AlphaPremultiplied,
    })
}

/// A view transform: a linear map applied after the page's own orientation.
struct View {
    name: &'static str,
    zoom: f64,
    linear: Affine,
}

const VIEWS: &[(&str, f64, [f64; 4])] = &[
    // Below 1 device pixel per image pixel on scans, so hayro resamples.
    ("fit 0.37", 0.37, [1.0, 0.0, 0.0, 1.0]),
    ("1x", 1.0, [1.0, 0.0, 0.0, 1.0]),
    ("fractional 1.7", 1.7, [1.0, 0.0, 0.0, 1.0]),
    ("rotate 90", 0.83, [0.0, 1.0, -1.0, 0.0]),
    ("rotate 180", 1.3, [-1.0, 0.0, 0.0, -1.0]),
    ("rotate 270", 0.61, [0.0, -1.0, 1.0, 0.0]),
    ("shear", 0.9, [1.0, 0.0, 0.35, 1.0]),
    ("reflect", 1.15, [-1.0, 0.0, 0.0, 1.0]),
];

/// Largest full render, keeping unoptimized test builds quick.
const MAX_VIEW_PIXELS: f64 = 1_200_000.0;

/// Renders `views` of the fixture as a 3x3 grid (plus one whole-view tile)
/// through the slice and stock hayro and returns the cases compared.
fn assert_fixture_matches_stock(rel_path: &str, bg: TileBackground) -> usize {
    let bytes = std::fs::read(repo_root().join(rel_path)).unwrap();
    let pdf = Pdf::new(bytes.clone()).unwrap();
    let page = &pdf.pages()[0];
    let (page_w, page_h) = page.render_dimensions();
    let base = page.initial_transform(true).to_kurbo();
    let mut slice = SinglePageSlice::open(bytes).unwrap();
    let mut cases = 0;
    for &(name, zoom, [a, b, c, d]) in VIEWS {
        let view = View {
            name,
            zoom,
            linear: Affine::new([a, b, c, d, 0.0, 0.0]),
        };
        // Keep scans within the test budget at every zoom.
        let area = f64::from(page_w) * f64::from(page_h) * view.zoom * view.zoom * 1.5;
        let zoom = if area > MAX_VIEW_PIXELS {
            view.zoom * (MAX_VIEW_PIXELS / area).sqrt()
        } else {
            view.zoom
        };
        // `base` maps the page to (0, 0, page_w, page_h) in device pixels.
        let bounds = (view.linear * Affine::scale(zoom)).transform_rect_bbox(Rect::new(
            0.0,
            0.0,
            f64::from(page_w),
            f64::from(page_h),
        ));
        let full =
            Affine::translate((-bounds.x0, -bounds.y0)) * view.linear * Affine::scale(zoom) * base;
        let full_w = bounds.width().ceil() as u32;
        let full_h = bounds.height().ceil() as u32;
        let (tile_w, tile_h) = (full_w.div_ceil(3), full_h.div_ceil(3));
        let mut tiles = vec![(0, 0, full_w, full_h)];
        for row in 0..3 {
            for col in 0..3 {
                let (x, y) = (col * tile_w, row * tile_h);
                if x < full_w && y < full_h {
                    tiles.push((x, y, tile_w.min(full_w - x), tile_h.min(full_h - y)));
                }
            }
        }
        for (x, y, w, h) in tiles {
            let matrix = Affine::translate((-f64::from(x), -f64::from(y))) * full;
            let ours = slice.render_tile(w, h, bg, matrix.as_coeffs()).unwrap();
            let stock = stock_render(&pdf, w, h, bg, matrix);
            if ours != stock {
                let differing = ours
                    .chunks_exact(4)
                    .zip(stock.chunks_exact(4))
                    .filter(|(a, b)| a != b)
                    .count();
                let worst = ours
                    .iter()
                    .zip(&stock)
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap_or(0);
                panic!(
                    "{rel_path} {}: tile at ({x}, {y}) {w}x{h}: {differing} pixels differ, by up to {worst}",
                    view.name
                );
            }
            cases += 1;
        }
    }
    cases
}

macro_rules! parity {
    ($($test:ident => $path:literal, $bg:ident;)*) => {
        $(
            #[test]
            fn $test() {
                assert!(assert_fixture_matches_stock($path, TileBackground::$bg) > 0);
            }
        )*
    };
}

parity! {
    ccitt_fax_scan => "native/pdf-page-ops/tests/fixtures/page-engine/fax-decimals.pdf", OpaqueWhite;
    ccitt_black_is_zero => "native/scan-cleanup/tests/fixtures/source-raster/ccitt-black0-decode1/input.pdf", OpaqueWhite;
    flate_bilevel => "native/scan-cleanup/tests/fixtures/source-raster/gray1-flate-0/input.pdf", Transparent;
    flate_gray_scan => "tests/fixtures/electron/test-scanned.pdf", OpaqueWhite;
    flate_rgb_predictor => "native/scan-cleanup/tests/fixtures/source-raster/predictor-15/input.pdf", OpaqueWhite;
    flate_rgb_ocr_source => "tests/fixtures/browser/rtl-ocr/sources/arabic.pdf", OpaqueWhite;
    jpeg_rgb_scan => "tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf", OpaqueWhite;
    jpeg_photo => "tests/fixtures/optimize-typeset-photo.pdf", Transparent;
    jpeg_gray => "native/scan-cleanup/tests/fixtures/source-raster/jpeg-gray/input.pdf", OpaqueWhite;
    jpx_rgb => "tests/fixtures/pdf-raster/complex49.pdf", OpaqueWhite;
    jpx_rgb_alpha => "native/pdf-page-ops/tests/fixtures/scan-raster-jpx/rgb-alpha.pdf", Transparent;
    jpx_gray16 => "native/pdf-page-ops/tests/fixtures/scan-raster-jpx/gray16.pdf", OpaqueWhite;
    jbig2_gray => "native/scan-cleanup/tests/fixtures/source-raster/jbig2-gray/input.pdf", OpaqueWhite;
    jbig2_soft_mask => "native/scan-cleanup/tests/fixtures/source-raster/jbig2-softmask/input.pdf", Transparent;
    soft_mask_downscaled => "native/scan-cleanup/tests/fixtures/source-raster/softmask-down/input.pdf", Transparent;
    soft_mask_upscaled => "native/scan-cleanup/tests/fixtures/source-raster/softmask-up-four/input.pdf", OpaqueWhite;
    soft_mask_over_background => "native/scan-cleanup/tests/fixtures/source-raster/softmask-over-background/input.pdf", OpaqueWhite;
    stencil_mask => "native/scan-cleanup/tests/fixtures/source-raster/stencil-down-true/input.pdf", Transparent;
    stencil_mask_inverted => "native/scan-cleanup/tests/fixtures/source-raster/stencil-up-inverted/input.pdf", OpaqueWhite;
    interpolated_upscale => "native/scan-cleanup/tests/fixtures/source-raster/up-bilinear-true/input.pdf", OpaqueWhite;
    interpolated_downscale => "native/scan-cleanup/tests/fixtures/source-raster/down-uneven-interpolate/input.pdf", OpaqueWhite;
    page_rotate_90 => "native/scan-cleanup/tests/fixtures/source-raster/rotation-90/input.pdf", OpaqueWhite;
    page_crop_box => "native/scan-cleanup/tests/fixtures/source-raster/crop-region/input.pdf", OpaqueWhite;
    text_generated => "tests/fixtures/electron/generated-text.pdf", OpaqueWhite;
    text_arabic_embedded_fonts => "native/pdf-page-ops/tests/fixtures/semtext/arabic-reference.pdf", Transparent;
    text_syriac_embedded_fonts => "native/pdf-page-ops/tests/fixtures/semtext/syriac-reference.pdf", OpaqueWhite;
    text_and_vector_semitic => "tests/fixtures/electron/interop/print-semitic/semitic.pdf", OpaqueWhite;
}
