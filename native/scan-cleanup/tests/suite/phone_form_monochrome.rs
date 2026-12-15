use evb_scan_cleanup::{
    engine::render::{clean_page_with_color, CleanupResult},
    io::png::decode_gray,
    BinarizationMode, CleanupOptions, LayoutMode, OutputMode,
};
use scan_primitives::{GrayImage, RgbImage};
use std::io::Cursor;
use zune_jpeg::{
    zune_core::{colorspace::ColorSpace, options::DecoderOptions},
    JpegDecoder,
};

const WIDTH: usize = 1480;
const HEIGHT: usize = 1980;
const FORM: &[u8] = include_bytes!("../fixtures/phone-form/photo-soft.jpg");
const WITNESS: &[u8] = include_bytes!("../fixtures/phone-form/photo-soft-witness.png");
const CONTROL: &[u8] = include_bytes!("../fixtures/phone-form/archival.jpg");

fn rgb_and_luma(jpeg: &[u8]) -> (GrayImage, RgbImage) {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let bytes = JpegDecoder::new_with_options(Cursor::new(jpeg), options)
        .decode()
        .unwrap();
    let rgb = if bytes.len() == WIDTH * HEIGHT {
        bytes.into_iter().flat_map(|value| [value; 3]).collect()
    } else {
        bytes
    };
    let luma = rgb
        .chunks_exact(3)
        .map(|pixel| {
            ((77 * u32::from(pixel[0])
                + 150 * u32::from(pixel[1])
                + 29 * u32::from(pixel[2])
                + 128)
                >> 8) as u8
        })
        .collect();
    (
        GrayImage::from_vec(WIDTH, HEIGHT, WIDTH, luma).unwrap(),
        RgbImage::from_vec(WIDTH, HEIGHT, rgb).unwrap(),
    )
}

fn render(
    image: &(GrayImage, RgbImage),
    dpi: f64,
    binarization: BinarizationMode,
    explicitly_requested_bw: bool,
) -> CleanupResult {
    let options = CleanupOptions {
        dpi,
        source_dpi: Some(dpi),
        output_mode: OutputMode::Bw,
        explicitly_requested_bw,
        layout: LayoutMode::Single,
        manual_skew_degrees: Some(0.0),
        binarization,
        crop_content: false,
        match_page_size: true,
        margins_mm: None,
        ..CleanupOptions::default()
    };
    let page = clean_page_with_color(&image.0, Some(&image.1), &options, 0)
        .unwrap()
        .outputs
        .remove(0);
    assert_eq!((page.image.width(), page.image.height()), (WIDTH, HEIGHT));
    assert_eq!(page.metadata.render_dpi, dpi);
    assert!(page.image.bilevel().is_some(), "must stay a one-bit raster");
    page
}

#[test]
fn soft_monochrome_form_retains_pen_and_open_print_counters() {
    let image = rgb_and_luma(FORM);
    let witness = decode_gray(WITNESS, (WIDTH * HEIGHT) as u64, HEIGHT as u32).unwrap();
    // Exercise the same render-page operation as a final PDF. A nominal
    // 72-DPI page longer than 500 mm is measured at 300 DPI internally;
    // this must not be confused with a real high-resolution source.
    for dpi in [72.0, 180.0, 300.0] {
        let (metadata, encoded) = super::requests::render_final_bilevel(
            evb_scan_cleanup::io::png::encode_rgb(&image.1).unwrap(),
            CleanupOptions {
                dpi,
                source_dpi: Some(dpi),
                output_mode: OutputMode::Bw,
                explicitly_requested_bw: true,
                layout: LayoutMode::Single,
                manual_skew_degrees: Some(0.0),
                crop_content: false,
                match_page_size: false,
                margins_mm: None,
                ..CleanupOptions::default()
            },
        );
        assert_eq!(metadata["sourceDpi"], dpi);
        assert_eq!(metadata["renderDpi"], dpi);
        let applied = metadata["binarizationDiagnostics"]["captureDetailApplied"]
            .as_bool()
            .unwrap_or_default();
        assert_eq!(applied, dpi != 300.0, "source placement {dpi} DPI");
        if !applied {
            continue;
        }
        let binary =
            evb_scan_cleanup::io::pbm::decode_p4(&encoded, (WIDTH * HEIGHT) as u64, HEIGHT as u32)
                .unwrap();
        assert_eq!((binary.width(), binary.height()), (WIDTH, HEIGHT));
        let mut ink = [0usize; 5];
        let mut total = [0usize; 5];
        for y in 0..HEIGHT {
            for (x, &kind) in witness.row(y).iter().enumerate() {
                if kind == 0 {
                    continue;
                }
                let kind = usize::from(kind);
                total[kind] += 1;
                ink[kind] += usize::from(binary.get(x, y) == 0);
            }
        }
        let fraction = |index: usize| {
            assert!(total[index] >= 500);
            ink[index] as f64 / total[index] as f64
        };
        assert!(fraction(1) >= 0.93, "{dpi}: missing print {:?}", ink);
        assert!(fraction(2) < 0.53, "{dpi}: filled counters {:?}", ink);
        assert!(fraction(3) >= 0.61, "{dpi}: missing pale pen {:?}", ink);
        assert!(fraction(4) >= 0.99, "{dpi}: broken rules {:?}", ink);
    }
}

#[test]
fn crisp_neutral_form_does_not_acquire_capture_correction() {
    let image = rgb_and_luma(CONTROL);
    let auto = render(&image, 180.0, BinarizationMode::Auto, true);
    let manual_otsu = render(&image, 180.0, BinarizationMode::Otsu, true);
    assert!(
        !auto
            .metadata
            .binarization_diagnostics
            .unwrap()
            .capture_detail_applied
    );
    assert_eq!(
        auto.image.bilevel().unwrap(),
        manual_otsu.image.bilevel().unwrap()
    );
}

// Browser and desktop can resolve Auto to a concrete B&W leaf before handing
// it to the engine. Only the original request flag changes capture treatment.
#[test]
fn auto_resolved_bw_does_not_receive_explicit_bw_capture_correction() {
    let output = render(&rgb_and_luma(FORM), 180.0, BinarizationMode::Auto, false);
    assert!(
        !output
            .metadata
            .binarization_diagnostics
            .unwrap()
            .capture_detail_applied
    );
}

// The 300dpi archival crop is the original crisp book scan used by the
// stroke-weight calibration, not a toned-down copy of the form fixture.
#[test]
fn crisp_archival_book_crop_keeps_legacy_monochrome_pixels() {
    let source = decode_gray(
        include_bytes!("../fixtures/rescue/luther-p5-diyarbakir-line.png"),
        160_000_000,
        40_000,
    )
    .unwrap();
    let render = |explicitly_requested_bw| {
        let options = CleanupOptions {
            dpi: 300.0,
            source_dpi: Some(300.0),
            output_mode: OutputMode::Bw,
            layout: LayoutMode::Single,
            explicitly_requested_bw,
            manual_skew_degrees: Some(0.0),
            crop_content: false,
            match_page_size: true,
            margins_mm: None,
            ..CleanupOptions::default()
        };
        evb_scan_cleanup::engine::render::clean_page(&source, &options, 0)
            .unwrap()
            .outputs
            .remove(0)
    };
    let explicit = render(true);
    let legacy = render(false);
    assert!(
        !explicit
            .metadata
            .binarization_diagnostics
            .unwrap()
            .capture_detail_applied
    );
    assert_eq!(
        explicit.image.bilevel().unwrap(),
        legacy.image.bilevel().unwrap()
    );
}

#[test]
fn detail_correction_does_not_erase_cropped_deskewed_form_labels() {
    use scan_primitives::{BinaryImage, ComponentMap, Point};

    let image = rgb_and_luma(FORM);
    let witness = decode_gray(WITNESS, (WIDTH * HEIGHT) as u64, HEIGHT as u32).unwrap();
    let render = |explicitly_requested_bw| {
        let options = CleanupOptions {
            dpi: 180.0,
            source_dpi: Some(180.0),
            output_mode: OutputMode::Bw,
            layout: LayoutMode::Single,
            explicitly_requested_bw,
            ..CleanupOptions::default()
        };
        clean_page_with_color(&image.0, Some(&image.1), &options, 0)
            .unwrap()
            .outputs
            .remove(0)
    };
    let reference = render(false);
    let candidate = render(true);
    assert!(
        candidate
            .metadata
            .binarization_diagnostics
            .unwrap()
            .capture_detail_applied
    );
    assert_eq!(
        (reference.image.width(), reference.image.height()),
        (candidate.image.width(), candidate.image.height())
    );
    assert_eq!(
        reference.metadata.forward_transform,
        candidate.metadata.forward_transform
    );
    let forward = candidate.metadata.forward_transform.unwrap();
    let candidates = BinaryImage::from_fn_parallel(WIDTH, HEIGHT, |x, y| witness.get(x, y) == 1);
    let glyphs = ComponentMap::from_binary(&candidates);
    let runs = glyphs.runs_by_component();
    let old = reference.image.bilevel().unwrap();
    let new = candidate.image.bilevel().unwrap();
    // A tiny pen loop touching a long rule is not its own component. Every
    // pixel of the original cleaned foreground must be accounted for locally,
    // even where a component-level match would hide a missing stroke.
    let nearby = scan_primitives::morphology::dilate(new, 1, 1);
    assert_eq!(old.subtract(&nearby).count_black(), 0);
    let raw_output = |x: usize, y: usize| {
        let p = forward.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
        if (0.0..old.width() as f64).contains(&p.x) && (0.0..old.height() as f64).contains(&p.y) {
            Some((p.x.floor() as usize, p.y.floor() as usize))
        } else {
            None
        }
    };
    let mut compared = 0;
    for glyph in glyphs.components() {
        if !(4..=125).contains(&glyph.area) {
            continue;
        }
        let mut original = 0;
        let mut modified = 0;
        for &(y, start, end) in runs.runs_for(glyph.label) {
            for x in start..end {
                if let Some((x, y)) = raw_output(x as usize, y as usize) {
                    original += usize::from(old.get(x, y));
                    modified += usize::from(
                        (y.saturating_sub(1)..=(y + 1).min(new.height() - 1)).any(|ny| {
                            (x.saturating_sub(1)..=(x + 1).min(new.width() - 1))
                                .any(|nx| new.get(nx, ny))
                        }),
                    );
                }
            }
        }
        if original * 2 >= glyph.area {
            compared += 1;
            assert!(
                modified > 0,
                "a captured small mark disappeared at {},{}; reference {original}/{}",
                glyph.left,
                glyph.top,
                glyph.area,
            );
        }
    }
    assert!(
        compared >= 300,
        "the oracle must sample the small printed labels"
    );
}
