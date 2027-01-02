use super::authored::assert_authored_pixels;
use evb_scan_cleanup::{
    io::png::{decode_gray, encode_gray},
    job::{render_planes, Rasters, RenderPlan},
    protocol::manifest_v3::CanvasScope,
    CleanupOptions, LayoutMode, OutputMode,
};
use scan_primitives::{Affine, BinaryImage, GrayImage, Point};

fn digit_at_rail(scale: usize, side: usize, text: bool) -> (Vec<u8>, BinaryImage) {
    let n = 480 * scale;
    let mut sheet = GrayImage::new(n, n, 255);
    let mut authored = BinaryImage::new(n, n);
    let point = |x, y| match side {
        0 => (x, y),
        1 => (n - 1 - x, y),
        2 => (y, x),
        _ => (y, n - 1 - x),
    };
    for y in 0..n {
        for x in 0..2 * scale {
            let (u, v) = point(x, y);
            sheet.set(u, v, 0);
        }
    }
    for x in 2 * scale..4 * scale {
        let (u, v) = point(x, n / 2);
        sheet.set(u, v, 0);
    }
    let mut digit = |left, top, rotate| {
        for x in 0..8 * scale {
            for y in 0..12 * scale {
                if (2 * scale..6 * scale).contains(&x) && (2 * scale..10 * scale).contains(&y) {
                    continue;
                }
                let (u, v) = if rotate {
                    point(left + x, top + y)
                } else {
                    (left + x, top + y)
                };
                sheet.set(u, v, 0);
                authored.set(u, v, true);
            }
        }
    };
    digit(4 * scale, n / 2, true);
    if text {
        for y in (100..360).step_by(28) {
            for x in (100..380).step_by(14) {
                digit(x * scale, y * scale, false);
            }
        }
    }
    (encode_gray(&sheet).unwrap(), authored)
}

fn assert_digit_at_rail(scale: usize, sides: impl IntoIterator<Item = usize>) {
    let mut failed = Vec::new();
    for side in sides {
        for text in [false, true] {
            let (input, authored) = digit_at_rail(scale, side, text);
            for output_mode in [
                OutputMode::Bw,
                OutputMode::Grayscale,
                OutputMode::Mixed,
                OutputMode::Color,
            ] {
                let options = CleanupOptions {
                    dpi: (150 * scale) as f64,
                    layout: LayoutMode::Single,
                    output_mode,
                    crop_content: false,
                    match_page_size: false,
                    margins_mm: None,
                    ..CleanupOptions::default()
                };
                for final_render in [false, true] {
                    let (_, outputs) = render_planes(RenderPlan {
                        options: &options,
                        source_page_index: 0,
                        rasters: Rasters {
                            input: &input,
                            analysis: None,
                            mask: None,
                            background: None,
                        },
                        trusted_foreground_jbig2: false,
                        analysis_dpi: None,
                        document_prior: None,
                        canvas_scope: CanvasScope::Page,
                        document_canvas: None,
                        pdf_page: None,
                        ink: None,
                        final_render,
                        outputs: vec![],
                    })
                    .unwrap();
                    let output = &outputs[0];
                    let transform: Affine =
                        serde_json::from_value(output.metadata["forwardTransform"].clone())
                            .unwrap();
                    let image = decode_gray(&output.planes["path"], 32_000_000, 8000).unwrap();
                    eprintln!(
                        "{} dpi, edge {side}, text {text}, {output_mode:?}, final {final_render}",
                        options.dpi
                    );
                    if std::panic::catch_unwind(|| {
                        assert_authored_pixels(&authored, |x, y| {
                            let p = transform.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                            p.x >= 0.
                                && p.y >= 0.
                                && p.x < image.width() as f64
                                && p.y < image.height() as f64
                                && image.get(p.x as usize, p.y as usize) < 200
                        })
                    })
                    .is_err()
                    {
                        failed.push((scale, side, text, output_mode, final_render));
                    }
                }
            }
        }
    }
    assert!(
        failed.is_empty(),
        "lost ink in {} cases: {failed:?}",
        failed.len()
    );
}

#[test]
fn digit_at_rail_survives_preview_and_export_150dpi() {
    assert_digit_at_rail(1, 0..4);
}

#[test]
fn digit_at_rail_survives_preview_and_export_300dpi() {
    assert_digit_at_rail(2, 0..4);
}

#[test]
fn digit_at_rail_survives_preview_and_export_600dpi_left() {
    assert_digit_at_rail(4, [0]);
}

#[test]
fn digit_at_rail_survives_preview_and_export_600dpi_right() {
    assert_digit_at_rail(4, [1]);
}

#[test]
fn digit_at_rail_survives_preview_and_export_600dpi_top() {
    assert_digit_at_rail(4, [2]);
}

#[test]
fn digit_at_rail_survives_preview_and_export_600dpi_bottom() {
    assert_digit_at_rail(4, [3]);
}
