use evb_scan_cleanup::{
    engine::render::{analyze_page_with_color_and_document_prior, clean_page},
    io::png::decode_image,
    CleanupOptions, LayoutMode, OutputMode,
};
use scan_primitives::{GrayImage, Point};
use std::{fs, path::Path};

fn uncropped_single_auto_options(dpi: f64) -> CleanupOptions {
    CleanupOptions {
        dpi,
        output_mode: OutputMode::Auto,
        layout: LayoutMode::Single,
        crop_content: false,
        match_page_size: false,
        margins_mm: None,
        ..CleanupOptions::default()
    }
}

fn assert_blank_sheet_with_fold_crease_is_bw(dpi: f64) {
    // Issue #1325: 1700 x 2400 at 300 DPI, paper 236, a five-pixel
    // vertical crease with depth 70 - 15 * distance from its centre.
    let mut page = GrayImage::new(1700, 2400, 236);
    for y in 300..=2100 {
        for x in 298usize..=302 {
            page.set(x, y, 236 - (70 - 15 * x.abs_diff(300)) as u8);
        }
    }
    let source = if dpi == 150.0 {
        page.resample_to_dimensions(850, 1200)
    } else {
        page
    };
    let cleaned = clean_page(&source, &uncropped_single_auto_options(dpi), 0).unwrap();
    let output = &cleaned.outputs[0];
    assert!(
        output.image.bilevel().is_some(),
        "{dpi} DPI crease-only page stayed continuous-tone: {:?}",
        cleaned.output_mode_recommendation,
    );
    assert_eq!(output.image.get(500, 500), 255, "paper stayed gray");
}

#[test]
fn auto_renders_a_blank_sheet_with_a_fold_crease_as_black_and_white_at_150_dpi() {
    assert_blank_sheet_with_fold_crease_is_bw(150.0);
}

#[test]
fn auto_renders_a_blank_sheet_with_a_fold_crease_as_black_and_white_at_300_dpi() {
    assert_blank_sheet_with_fold_crease_is_bw(300.0);
}

fn assert_single_serifed_page_number_preserved(
    width: usize,
    stem: usize,
    height: usize,
    value: u8,
    with_crease: bool,
) {
    let options = uncropped_single_auto_options(300.0);
    let mut numbered = GrayImage::new(1700, 2400, 236);
    if with_crease {
        for y in 900..940 {
            for x in 298usize..=302 {
                numbered.set(x, y, 236 - (70 - 15 * x.abs_diff(300)) as u8);
            }
        }
    }
    let left = 900 + (width - stem) / 2;
    for y in 1600..1600 + height {
        for x in 900..900 + width {
            if (left..left + stem).contains(&x) || !(1604..1600 + height - 4).contains(&y) {
                numbered.set(x, y, value);
            }
        }
    }
    let cleaned = clean_page(&numbered, &options, 0).unwrap();
    let output = &cleaned.outputs[0].image;
    // Read each source pixel at its centre: the numeral may have been
    // thresholded on a finer grid than the scan.
    let forward = cleaned.outputs[0].metadata.forward_transform.unwrap();
    let at_source = |x: usize, y: usize| {
        let point = forward.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
        output.get(point.x.floor() as usize, point.y.floor() as usize)
    };
    let ink = (1600..1600 + height)
        .flat_map(|y| (900..900 + width).map(move |x| (x, y)))
        .filter(|&(x, y)| at_source(x, y) < 250)
        .count();
    assert_eq!(
        ink,
        width * 8 + stem * (height - 8),
        "{width}x{height}, ink {value}, crease {with_crease}: numeral lost ink; {:?}",
        cleaned.output_mode_recommendation,
    );
}

#[test]
fn auto_preserves_single_serifed_page_number_12x64_stem2_ink32_with_crease() {
    assert_single_serifed_page_number_preserved(12, 2, 64, 32, true);
}

#[test]
fn auto_preserves_single_serifed_page_number_16x64_stem2_ink32_with_crease() {
    assert_single_serifed_page_number_preserved(16, 2, 64, 32, true);
}

#[test]
fn auto_preserves_single_serifed_page_number_8x64_stem4_ink32() {
    assert_single_serifed_page_number_preserved(8, 4, 64, 32, false);
}

#[test]
fn auto_preserves_single_serifed_page_number_10x64_stem6_ink32() {
    assert_single_serifed_page_number_preserved(10, 6, 64, 32, false);
}

#[test]
fn auto_preserves_single_serifed_page_number_12x64_stem4_ink32() {
    assert_single_serifed_page_number_preserved(12, 4, 64, 32, false);
}

#[test]
fn auto_preserves_single_serifed_page_number_8x64_stem4_ink185() {
    assert_single_serifed_page_number_preserved(8, 4, 64, 185, false);
}

#[test]
fn auto_preserves_single_serifed_page_number_6x40_stem4_ink32() {
    assert_single_serifed_page_number_preserved(6, 4, 40, 32, false);
}

#[test]
fn auto_preserves_single_serifed_page_number_6x40_stem4_ink80() {
    assert_single_serifed_page_number_preserved(6, 4, 40, 80, false);
}

#[test]
fn auto_preserves_single_serifed_page_number_6x40_stem4_ink185() {
    assert_single_serifed_page_number_preserved(6, 4, 40, 185, false);
}

// Issue #1338's full-size 300 DPI title page, including the scanner blur.
fn blur_gray(source: &GrayImage, kernel: &[u32]) -> GrayImage {
    let divisor = kernel.iter().sum::<u32>().pow(2);
    let mut horizontal = vec![0u32; source.width() * source.height()];
    for y in 0..source.height() {
        for x in 0..source.width() {
            horizontal[y * source.width() + x] = kernel
                .iter()
                .enumerate()
                .map(|(i, weight)| {
                    let column = (x + i)
                        .saturating_sub(kernel.len() / 2)
                        .min(source.width() - 1);
                    weight * u32::from(source.get(column, y))
                })
                .sum();
        }
    }
    let mut output = source.clone();
    for y in 0..source.height() {
        for x in 0..source.width() {
            let sum: u32 = kernel
                .iter()
                .enumerate()
                .map(|(i, weight)| {
                    let row = (y + i)
                        .saturating_sub(kernel.len() / 2)
                        .min(source.height() - 1);
                    weight * horizontal[row * source.width() + x]
                })
                .sum();
            output.set(x, y, ((sum + divisor / 2) / divisor) as u8);
        }
    }
    output
}

#[test]
fn auto_preserves_soft_hairlines_even_when_the_letters_are_tall() {
    for stem in [2, 3] {
        for dpi in [
            150.0, 180.0, 200.0, 300.0, 400.0, 420.0, 600.0, 800.0, 1200.0,
        ] {
            assert_soft_crossbar_preserved(stem, dpi);
        }
    }
}

fn assert_soft_crossbar_preserved(stem: usize, dpi: f64) {
    // Identical ink with different PDF page sizes. The thin crossbars are
    // only partly covered even when analysis sees a reduced thumbnail.
    let mut page = GrayImage::new(640, 800, 255);
    for line in 0..24 {
        for glyph in 0..32 {
            let left = 64 + 16 * glyph;
            let top = 80 + 26 * line;
            for y in top..top + 14 {
                for offset in 0..stem {
                    page.set(left + offset, y, 24);
                    page.set(left + 9 - offset, y, 24);
                }
            }
            for x in left + stem..left + 10 - stem {
                page.set(x, top + 6, 156);
                page.set(x, top + 7, 156);
            }
        }
    }
    let source = blur_gray(&page, &[1, 4, 1]);
    let options = CleanupOptions {
        dpi,
        output_mode: OutputMode::Auto,
        ..CleanupOptions::default()
    };
    let cleaned = clean_page(&source, &options, 0).unwrap();
    let output = &cleaned.outputs[0];
    let forward = output.metadata.forward_transform.unwrap();
    // Sample the middle of a crossbar, away from both vertical stems.
    let crossbar = forward.apply(Point::new(
        64.0 + 16.0 * 10.0 + 4.5,
        80.0 + 26.0 * 10.0 + 6.5,
    ));
    let tone = output
        .image
        .get(crossbar.x.floor() as usize, crossbar.y.floor() as usize);
    assert!(
        (32..224).contains(&tone),
        "lost soft crossbar ({tone}) at {dpi} dpi, {stem} px stem: {:?}",
        cleaned.output_mode_recommendation
    );
}

fn synthetic_title_print_page() -> GrayImage {
    let mut print = GrayImage::new(1700, 2400, 224);
    for (top, glyphs) in [(600, 8), (900, 6), (1200, 9)] {
        for glyph in 0..glyphs {
            let left = 300 + glyph * 120;
            for y in top..top + 90 {
                for x in left..left + 70 {
                    if x < left + 14 || x >= left + 56 || y < top + 12 {
                        print.set(x, y, 40);
                    }
                }
            }
        }
    }
    print
}

fn pencil_note_page_and_depth(value: u8) -> (GrayImage, u8) {
    let mut page = synthetic_title_print_page();
    for x in 1150..=1530 {
        let y = (940.0 + 40.0 * ((x - 1150) as f64 * 18.0 / 380.0).sin()).round() as usize;
        for row in y - 1..=y + 1 {
            page.set(x, row, value);
        }
    }
    let page = blur_gray(&page, &[1, 4, 6, 4, 1]);
    let note_depth = (895..986)
        .flat_map(|y| (1150..=1530).map(move |x| (x, y)))
        .map(|(x, y)| 224 - page.get(x, y))
        .max()
        .unwrap();
    (page, note_depth)
}

// Issue #1345: small pencil rings must not depend on the surrounding page size.
fn assert_faint_pencil_rings_preserved(dpi: f64) {
    let scale = if dpi == 150.0 { 1 } else { 2 };
    let mut page = GrayImage::new(1240 * scale, 1754 * scale, 224);
    for (top, glyphs) in [(350, 7), (600, 6), (850, 8), (1100, 7)] {
        for glyph in 0..glyphs {
            let left = 160 + glyph * 65;
            for y in top * scale..(top + 60) * scale {
                for x in left * scale..(left + 40) * scale {
                    if x < (left + 9) * scale || x >= (left + 31) * scale || y < (top + 8) * scale {
                        page.set(x, y, 40);
                    }
                }
            }
        }
    }
    let mut rings = Vec::new();
    for (radius, row) in [(10, 400), (20, 700), (40, 1000)] {
        for column in [900, 1050] {
            let (cx, cy) = (column * scale, row * scale);
            let mut pixels = Vec::new();
            for y in cy - radius - 2..=cy + radius + 2 {
                for x in cx - radius - 2..=cx + radius + 2 {
                    let distance = (x as f64 - cx as f64).hypot(y as f64 - cy as f64);
                    if (distance - radius as f64).abs() <= 1.0 {
                        page.set(x, y, 194);
                        pixels.push((x, y));
                    }
                }
            }
            rings.push((radius, cx, cy, pixels));
        }
    }
    let cleaned = clean_page(
        &blur_gray(&page, &[1, 2, 1]),
        &uncropped_single_auto_options(dpi),
        0,
    )
    .unwrap();
    let output = &cleaned.outputs[0].image;
    assert!(
        output.bilevel().is_some(),
        "{dpi} DPI rings changed Auto to grayscale"
    );
    let forward = cleaned.outputs[0].metadata.forward_transform.unwrap();
    let at_source = |x: usize, y: usize| {
        let point = forward.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
        output.get(point.x.floor() as usize, point.y.floor() as usize)
    };
    for (radius, cx, cy, pixels) in rings {
        let kept = pixels
            .iter()
            .filter(|&&(x, y)| at_source(x, y) < 200)
            .count();
        if dpi == 150.0 {
            assert_eq!(kept, pixels.len(), "radius {radius}: faint ring lost ink");
        }
        // The 300 DPI render maps the canonical 150 DPI contour. Pixel
        // counts may differ with sampling, but every arc must remain visible.
        let mut arcs = [false; 8];
        for (x, y) in pixels {
            if at_source(x, y) < 200 {
                let arc = usize::from(x >= cx) * 4
                    + usize::from(y >= cy) * 2
                    + usize::from(x.abs_diff(cx) >= y.abs_diff(cy));
                arcs[arc] = true;
            }
        }
        assert!(
            arcs.iter().all(|&kept| kept),
            "{dpi} DPI radius {radius}: ring lost an arc"
        );
        assert_eq!(at_source(cx, cy), 255, "radius {radius}: ring filled in");
    }
}

#[test]
fn auto_keeps_faint_pencil_rings_at_150_dpi() {
    assert_faint_pencil_rings_preserved(150.0);
}

#[test]
fn auto_keeps_faint_pencil_rings_at_300_dpi() {
    assert_faint_pencil_rings_preserved(300.0);
}

fn assert_faint_connected_pencil_note_kept(value: u8, crop_content: bool) {
    let (page, _) = pencil_note_page_and_depth(value);
    let options = CleanupOptions {
        crop_content,
        ..uncropped_single_auto_options(300.0)
    };
    let cleaned = clean_page(&page, &options, 0).unwrap();
    let result = &cleaned.outputs[0];
    let output = &result.image;
    let transform = result.metadata.forward_transform.unwrap();
    let kept_columns = (1150..=1530)
        .filter(|&x| {
            (895..986).any(|y| {
                let point = transform.apply(Point::new(x as f64, y as f64));
                point.x >= 0.0
                    && point.y >= 0.0
                    && point.x.round() < output.width() as f64
                    && point.y.round() < output.height() as f64
                    && output.get(point.x.round() as usize, point.y.round() as usize) < 250
            })
        })
        .count();
    assert_eq!(
        kept_columns, 381,
        "pencil value {value}, crop {crop_content}: only {kept_columns} of 381 columns survived"
    );
    let print = transform.apply(Point::new(306.0, 640.0));
    assert!(
        output.get(print.x.round() as usize, print.y.round() as usize) < 60,
        "dark print lost its tone"
    );
    if !crop_content {
        assert_eq!(output.get(1400, 1400), 255, "unmarked paper stayed gray");
    }
}

fn assert_disconnected_verso_text_removed(value: u8, crop_content: bool) {
    let (_, note_depth) = pencil_note_page_and_depth(value);
    let print = synthetic_title_print_page();
    // Disconnected reverse-side glyphs at the same depth, mirrored and
    // blurred twice, must not borrow continuity across their paper gaps.
    let mut verso = GrayImage::new(1700, 2400, 224);
    for row in 0..5 {
        for glyph in 0..10 {
            let left = 150 + glyph * 38;
            let top = 1450 + row * 55;
            for y in top..top + 30 {
                for x in left..left + 18 {
                    if x < left + 3 || y < top + 3 || (top + 14..top + 17).contains(&y) {
                        verso.set(1699 - x, y, value);
                    }
                }
            }
        }
    }
    let verso = blur_gray(&blur_gray(&verso, &[1, 4, 6, 4, 1]), &[1, 4, 6, 4, 1]);
    let verso_depth = 224 - verso.data().iter().min().unwrap();
    let mut control = blur_gray(&print, &[1, 4, 6, 4, 1]);
    for (ink, &back) in control.data_mut().iter_mut().zip(verso.data()) {
        let depth = (u32::from(224 - back) * u32::from(note_depth) + u32::from(verso_depth) / 2)
            / u32::from(verso_depth);
        *ink = (*ink).min(224 - depth as u8);
    }
    let options = uncropped_single_auto_options(300.0);
    if !crop_content {
        let cleaned = clean_page(&control, &options, 0).unwrap();
        let output = &cleaned.outputs[0].image;
        assert!(
            output.bilevel().is_some(),
            "verso value {value} made Auto grayscale"
        );
        let remaining = (1440..1710)
            .flat_map(|y| (1140..1555).map(move |x| (x, y)))
            .filter(|&(x, y)| output.get(x, y) < 250)
            .count();
        assert_eq!(remaining, 0, "verso value {value} left {remaining} pixels");
    } else {
        let cropped = clean_page(
            &control,
            &CleanupOptions {
                crop_content: true,
                ..options
            },
            0,
        )
        .unwrap();
        let content = cropped.outputs[0].metadata.content_box.unwrap();
        assert!(
            content.right() < 1400.0 && content.bottom() < 1400.0,
            "verso value {value} expanded the print crop: {content:?}"
        );
    }
}

#[test]
fn auto_keeps_faint_connected_pencil_value_190_uncropped() {
    assert_faint_connected_pencil_note_kept(190, false);
}

#[test]
fn auto_keeps_faint_connected_pencil_value_190_cropped() {
    assert_faint_connected_pencil_note_kept(190, true);
}

#[test]
fn auto_keeps_faint_connected_pencil_value_175_uncropped() {
    assert_faint_connected_pencil_note_kept(175, false);
}

#[test]
fn auto_keeps_faint_connected_pencil_value_175_cropped() {
    assert_faint_connected_pencil_note_kept(175, true);
}

#[test]
fn auto_keeps_faint_connected_pencil_value_160_uncropped() {
    assert_faint_connected_pencil_note_kept(160, false);
}

#[test]
fn auto_keeps_faint_connected_pencil_value_160_cropped() {
    assert_faint_connected_pencil_note_kept(160, true);
}

#[test]
fn auto_removes_disconnected_verso_value_190_uncropped() {
    assert_disconnected_verso_text_removed(190, false);
}

#[test]
fn auto_removes_disconnected_verso_value_190_cropped() {
    assert_disconnected_verso_text_removed(190, true);
}

#[test]
fn auto_removes_disconnected_verso_value_175_uncropped() {
    assert_disconnected_verso_text_removed(175, false);
}

#[test]
fn auto_removes_disconnected_verso_value_175_cropped() {
    assert_disconnected_verso_text_removed(175, true);
}

#[test]
fn auto_removes_disconnected_verso_value_160_uncropped() {
    assert_disconnected_verso_text_removed(160, false);
}

#[test]
fn auto_removes_disconnected_verso_value_160_cropped() {
    assert_disconnected_verso_text_removed(160, true);
}

// Sparse rectilinear glyphs cannot borrow bounding-box extent; a genuine
// note cannot republish unrelated verso ink or the physical rail.
fn assert_verso_and_rail_isolation(case: &str, note: bool, rail: bool, large: bool) {
    let mut page = synthetic_title_print_page();
    if note {
        for x in 1150..=1530 {
            let y = (940.0 + 40.0 * ((x - 1150) as f64 * 18.0 / 380.0).sin()).round() as usize;
            for row in y - 1..=y + 1 {
                page.set(x, row, 190);
            }
        }
    }
    let mut page = blur_gray(&page, &[1, 4, 6, 4, 1]);
    if rail {
        for y in 40..2360 {
            for x in 0..5 {
                page.set(x, y, 132 + (x * 9) as u8);
            }
        }
    } else {
        let mut verso = GrayImage::new(1700, 2400, 224);
        let (width, height, stroke, pitch, count) = if large {
            (250, 180, 4, 300, 3)
        } else {
            (18, 30, 3, 38, 10)
        };
        for glyph in 0..count {
            let left = 150 + glyph * pitch;
            let top = 1500;
            for y in top..top + height {
                for x in left..left + width {
                    if x < left + stroke
                        || y < top + stroke
                        || (top + height / 2..top + height / 2 + stroke).contains(&y)
                        || y >= top + height - stroke
                    {
                        verso.set(1699 - x, y, 190);
                    }
                }
            }
        }
        let verso = blur_gray(&blur_gray(&verso, &[1, 4, 6, 4, 1]), &[1, 4, 6, 4, 1]);
        for (ink, &back) in page.data_mut().iter_mut().zip(verso.data()) {
            *ink = (*ink).min(back);
        }
    }
    let result = clean_page(&page, &uncropped_single_auto_options(300.0), 0).unwrap();
    let output = &result.outputs[0].image;
    assert!(
        output.bilevel().is_some(),
        "{case} changed Auto to grayscale"
    );
    let forward = result.outputs[0].metadata.forward_transform.unwrap();
    let at_source = |x: usize, y: usize| {
        let point = forward.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
        output.get(point.x.floor() as usize, point.y.floor() as usize)
    };
    assert_eq!(
        (1450..1700)
            .flat_map(|y| (750..1600).map(move |x| (x, y)))
            .filter(|&(x, y)| at_source(x, y) < 250)
            .count(),
        0,
        "{case} kept show-through"
    );
    // The rail band in output pixels: the leaf may sit on a finer grid.
    let rail_columns = forward.apply(Point::new(5.0, 0.0)).x.ceil() as usize;
    assert_eq!(
        (0..rail_columns)
            .map(|x| (0..output.height())
                .filter(|&y| output.get(x, y) < 250)
                .count())
            .max()
            .unwrap(),
        0,
        "{case} kept the physical rail"
    );
    if note {
        assert_eq!(
            (1150..=1530)
                .filter(|&x| (895..986).any(|y| at_source(x, y) < 250))
                .count(),
            381,
            "{case} lost the note"
        );
    }
}

#[test]
fn auto_verso_and_rail_isolation_large_verso() {
    assert_verso_and_rail_isolation("large-verso", false, false, true);
}

#[test]
fn auto_verso_and_rail_isolation_note_plus_rail() {
    assert_verso_and_rail_isolation("note-plus-rail", true, true, false);
}

#[test]
fn auto_verso_and_rail_isolation_rail_control() {
    assert_verso_and_rail_isolation("rail-control", false, true, false);
}

#[test]
fn auto_verso_and_rail_isolation_note_plus_small_verso() {
    assert_verso_and_rail_isolation("note-plus-small-verso", true, false, false);
}

// The original 1915 title leaf has a looping word and a separate digit 5.
fn assert_real_1915_title_leaf_pencil_kept(crop_content: bool) {
    let real = decode_image(
        include_bytes!("../fixtures/pencil/title-page-pencil-150dpi.png"),
        10_000_000,
        3_000,
    )
    .unwrap()
    .gray;
    let result = clean_page(
        &real,
        &CleanupOptions {
            crop_content,
            ..uncropped_single_auto_options(150.0)
        },
        0,
    )
    .unwrap();
    let output = &result.outputs[0].image;
    let transform = result.outputs[0].metadata.forward_transform.unwrap();
    let authored = (503..615).filter(|&x| (535..590).any(|y| real.get(x, y) < 200));
    for x in authored {
        assert!(
            (535..590).filter(|&y| real.get(x, y) < 200).any(|y| {
                let p = transform.apply(Point::new(x as f64, y as f64));
                output.get(p.x.round() as usize, p.y.round() as usize) < 128
            }),
            "real pencil column {x} vanished, crop {crop_content}"
        );
    }
}

#[test]
fn auto_keeps_real_1915_title_leaf_pencil_uncropped() {
    assert_real_1915_title_leaf_pencil_kept(false);
}

#[test]
fn auto_keeps_real_1915_title_leaf_pencil_cropped() {
    assert_real_1915_title_leaf_pencil_kept(true);
}

fn assert_soft_gutter_low_resolution_page_stays_grayscale(page: usize) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/split");
    let name = format!("spread-soft-gutter-{page:02}.png");
    let decoded = decode_image(&fs::read(root.join(&name)).unwrap(), 10_000_000, 3_000).unwrap();
    let result = analyze_page_with_color_and_document_prior(
        &decoded.gray,
        Some(&decoded.rgb),
        &CleanupOptions {
            dpi: 81.706_763_504_312_3,
            output_mode: OutputMode::Auto,
            normalize_illumination: false,
            crop_content: false,
            ..CleanupOptions::default()
        },
        None,
    )
    .unwrap();
    let recommendation = result
        .output_mode_recommendation
        .expect("automatic mode emits a recommendation");
    println!(
        "CLASSIFICATION_MATRIX\t{name}\t{:?}\t{:.6}\t{:?}",
        recommendation.mode, recommendation.confidence, recommendation.reason
    );
    assert_eq!(
        recommendation.mode,
        OutputMode::Grayscale,
        "{name}: {recommendation:?}"
    );
    assert!(
        recommendation.confidence >= 0.75,
        "{name}: {recommendation:?}"
    );
    assert!(
        recommendation.diagnostics.bilevel_fidelity_veto,
        "{name}: the low-resolution soft-edge guard was not recorded"
    );
    assert!(
        recommendation.diagnostics.soft_edge_to_ink_ratio >= 0.05,
        "{name}: the grayscale decision lacked measured soft-edge evidence"
    );
}

#[test]
fn soft_gutter_low_resolution_scan_01_keeps_soft_text_in_grayscale() {
    assert_soft_gutter_low_resolution_page_stays_grayscale(1);
}

#[test]
fn soft_gutter_low_resolution_scan_02_keeps_soft_text_in_grayscale() {
    assert_soft_gutter_low_resolution_page_stays_grayscale(2);
}

#[test]
fn soft_gutter_low_resolution_scan_03_keeps_soft_text_in_grayscale() {
    assert_soft_gutter_low_resolution_page_stays_grayscale(3);
}

#[test]
fn soft_gutter_low_resolution_scan_04_keeps_soft_text_in_grayscale() {
    assert_soft_gutter_low_resolution_page_stays_grayscale(4);
}

#[test]
fn a_book_fore_edge_strip_does_not_make_a_text_page_color() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/leaf-edge/fore-edge-strip-150dpi.png");
    let decoded = decode_image(&fs::read(path).unwrap(), 10_000_000, 3_000).unwrap();
    // The same soft edges can stand for quite different stroke widths.
    // The original ~420 dpi book supports a stencil. At 2x the analysis
    // grid, the sampled stroke is still narrower than the print floor.
    for (source_dpi, expected) in [
        (420.0, OutputMode::Bw),
        (300.0, OutputMode::Grayscale),
        (150.0, OutputMode::Grayscale),
    ] {
        let result = analyze_page_with_color_and_document_prior(
            &decoded.gray,
            Some(&decoded.rgb),
            &CleanupOptions {
                dpi: 150.0,
                source_dpi: Some(source_dpi),
                output_mode: OutputMode::Auto,
                normalize_illumination: false,
                crop_content: false,
                ..CleanupOptions::default()
            },
            None,
        )
        .unwrap();
        let recommendation = result
            .output_mode_recommendation
            .expect("automatic mode emits a recommendation");
        assert_eq!(recommendation.mode, expected, "{recommendation:?}");
        assert!(
            !recommendation.diagnostics.significant_color,
            "{recommendation:?}"
        );
    }
}

#[test]
fn a_book_fore_edge_strip_stays_outside_the_content_crop() {
    // The strip runs along the recto's right border, a few pixels inside the
    // raster where the page's own lighter edge lies beyond it. Kept in the
    // crop, a B&W render published it as a black bar beside the text.
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/leaf-edge/fore-edge-strip-150dpi.png");
    let decoded = decode_image(&fs::read(path).unwrap(), 10_000_000, 3_000).unwrap();
    let result = analyze_page_with_color_and_document_prior(
        &decoded.gray,
        Some(&decoded.rgb),
        &CleanupOptions {
            dpi: 150.0,
            output_mode: OutputMode::Bw,
            crop_content: true,
            ..CleanupOptions::default()
        },
        None,
    )
    .unwrap();
    let content = result.outputs[0]
        .content_box
        .expect("a text page has a content box");
    // Text ink ends at x = 666; the strip occupies the last eight columns.
    assert!(content.right() >= 667.0, "the crop cut text: {content:?}");
    assert!(
        content.right() <= 700.0,
        "the crop kept the fore-edge strip: {content:?}"
    );
}
