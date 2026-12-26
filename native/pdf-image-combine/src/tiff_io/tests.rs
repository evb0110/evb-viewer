use super::*;
use std::{
    env, fs,
    io::BufWriter,
    path::{Path, PathBuf},
    process,
    time::{SystemTime, UNIX_EPOCH},
};
use tiff::{
    encoder::{
        colortype::{self, ColorType},
        Rational, TiffEncoder,
    },
    tags::{ResolutionUnit, Tag},
};

#[test]
fn applies_all_tiff_orientation_transforms() {
    let expected = [
        (1, 3, 2, vec![1, 2, 3, 4, 5, 6]),
        (2, 3, 2, vec![3, 2, 1, 6, 5, 4]),
        (3, 3, 2, vec![6, 5, 4, 3, 2, 1]),
        (4, 3, 2, vec![4, 5, 6, 1, 2, 3]),
        (5, 2, 3, vec![1, 4, 2, 5, 3, 6]),
        (6, 2, 3, vec![4, 1, 5, 2, 6, 3]),
        (7, 2, 3, vec![6, 3, 5, 2, 4, 1]),
        (8, 2, 3, vec![3, 6, 2, 5, 1, 4]),
    ];

    for (orientation, expected_width, expected_height, expected_pixels) in expected {
        let (oriented_width, oriented_height, pixels) =
            orient_tiff_pixels((1..=6).collect(), 3, 2, 1, orientation).unwrap();
        assert_eq!(
            (oriented_width, oriented_height),
            (expected_width, expected_height)
        );
        assert_eq!(pixels, expected_pixels, "orientation {orientation}");
    }
}

#[test]
fn reads_tiff_pages_for_pdf_with_resolution() {
    let input_path = temp_tiff_path("pdf-input");
    write_tiff::<colortype::RGB8>(&input_path, 2, 1, &[255, 0, 0, 0, 255, 0], 300);

    let mut pages = Vec::new();
    visit_tiff_pdf_pages(&input_path, 1_000_000, None, 10, |page| {
        pages.push(page);
        Ok(())
    })
    .unwrap();

    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].width, 2);
    assert_eq!(pages[0].height, 1);
    assert_eq!(pages[0].dpi_x, 300);
    assert_eq!(pages[0].dpi_y, 300);
    assert_eq!(pages[0].color_space, "DeviceRGB");
    match &pages[0].payload {
        ImagePayload::RawFlate {
            data,
            decode_params,
        } => {
            assert!(!data.is_empty());
            assert!(decode_params.contains("/Colors 3"));
            assert!(decode_params.contains("/Columns 2"));
        }
        _ => panic!("expected flate payload"),
    }

    let _ = fs::remove_file(input_path);
}

#[test]
fn applies_tiff_orientation_before_building_pdf_page() {
    let page = build_tiff_pdf_page(
        2,
        1,
        (300, 300),
        TiffColorType::RGB(8),
        6,
        false,
        DecodingResult::U8(vec![255, 0, 0, 0, 255, 0]),
    )
    .unwrap();

    assert_eq!((page.width, page.height), (1, 2));
    assert_eq!((page.dpi_x, page.dpi_y), (300, 300));
}

#[test]
fn combines_tiff_pages_with_their_own_samples_and_resolution() {
    let color_path = temp_tiff_path("combine-color");
    let gray_path = temp_tiff_path("combine-gray-rgb");
    let alpha_path = temp_tiff_path("combine-alpha");
    let output_path = temp_tiff_path("combine-output");
    write_tiff::<colortype::RGB8>(&color_path, 2, 1, &[255, 0, 0, 0, 255, 0], 72);
    write_tiff::<colortype::RGB8>(&gray_path, 2, 1, &[16, 16, 16, 240, 240, 240], 144);
    write_tiff::<colortype::RGBA8>(&alpha_path, 1, 1, &[10, 20, 30, 40], 300);
    fs::write(&output_path, b"old-output").unwrap();

    combine_tiff_pages(
        &[color_path.clone(), gray_path.clone(), alpha_path.clone()],
        &output_path,
        1_000_000,
        10,
        None,
    )
    .unwrap();

    let file = File::open(&output_path).unwrap();
    let mut decoder = Decoder::new(BufReader::new(file)).unwrap();
    assert_next_page(
        &mut decoder,
        TiffColorType::RGB(8),
        &[255, 0, 0, 0, 255, 0],
        72.0,
    );
    decoder.next_image().unwrap();
    assert_next_page(&mut decoder, TiffColorType::Gray(8), &[16, 240], 144.0);
    decoder.next_image().unwrap();
    assert_next_page(
        &mut decoder,
        TiffColorType::RGBA(8),
        &[10, 20, 30, 40],
        300.0,
    );
    assert!(!decoder.more_images());

    let _ = fs::remove_file(color_path);
    let _ = fs::remove_file(gray_path);
    let _ = fs::remove_file(alpha_path);
    let _ = fs::remove_file(output_path);
}

#[test]
fn export_keeps_each_axis_resolution_of_unequal_tiff_pages() {
    // A 600 x 600 frame at 300 x 150 dpi keeps both densities in the export.
    let gray_path = temp_tiff_path("export-axes-gray");
    let rgb_path = temp_tiff_path("export-axes-rgb");
    let output_path = temp_tiff_path("export-axes-output");
    let rgb: Vec<u8> = (0..600 * 600).flat_map(|i| [i as u8, 64, 32]).collect();
    fs::write(
        &gray_path,
        tiff_with_axes::<colortype::Gray8>(&vec![128; 600 * 600], 600, 600, 1),
    )
    .unwrap();
    fs::write(
        &rgb_path,
        tiff_with_axes::<colortype::RGB8>(&rgb, 600, 600, 1),
    )
    .unwrap();

    combine_tiff_pages(
        &[gray_path.clone(), rgb_path.clone()],
        &output_path,
        1_000_000,
        10,
        None,
    )
    .unwrap();

    let mut decoder = Decoder::new(BufReader::new(File::open(&output_path).unwrap())).unwrap();
    for _ in 0..2 {
        assert_eq!(read_resolution_tag(&mut decoder, Tag::XResolution), 300.0);
        assert_eq!(read_resolution_tag(&mut decoder, Tag::YResolution), 150.0);
        if decoder.more_images() {
            decoder.next_image().unwrap();
        }
    }
    assert!(!decoder.more_images());

    let _ = fs::remove_file(gray_path);
    let _ = fs::remove_file(rgb_path);
    let _ = fs::remove_file(output_path);
}

#[test]
fn explicit_export_dpi_sets_both_axes() {
    let input_path = temp_tiff_path("export-dpi-input");
    let output_path = temp_tiff_path("export-dpi-output");
    fs::write(
        &input_path,
        tiff_with_axes::<colortype::Gray8>(&vec![128; 600 * 600], 600, 600, 1),
    )
    .unwrap();

    combine_tiff_pages(
        std::slice::from_ref(&input_path),
        &output_path,
        1_000_000,
        10,
        Some(200),
    )
    .unwrap();

    let mut decoder = Decoder::new(BufReader::new(File::open(&output_path).unwrap())).unwrap();
    assert_eq!(read_resolution_tag(&mut decoder, Tag::XResolution), 200.0);
    assert_eq!(read_resolution_tag(&mut decoder, Tag::YResolution), 200.0);

    let _ = fs::remove_file(input_path);
    let _ = fs::remove_file(output_path);
}

fn read_resolution_tag<R: Read + Seek>(decoder: &mut Decoder<R>, tag: Tag) -> f64 {
    match decoder.find_tag(tag).unwrap() {
        Some(TiffIfdValue::Rational(numerator, denominator)) => {
            f64::from(numerator) / f64::from(denominator)
        }
        other => panic!("{tag:?} is not a rational: {other:?}"),
    }
}

#[test]
fn combines_netpbm_pages_with_their_own_samples() {
    let color_path = temp_tiff_path("combine-ppm-color");
    let gray_rgb_path = temp_tiff_path("combine-ppm-gray");
    let gray_path = temp_tiff_path("combine-pgm-gray");
    let output_path = temp_tiff_path("combine-netpbm-output");
    fs::write(&color_path, b"P6\n2 1\n255\n\xff\x00\x00\x00\xff\x00").unwrap();
    fs::write(&gray_rgb_path, b"P6\n2 1\n255\n\x10\x10\x10\xf0\xf0\xf0").unwrap();
    fs::write(&gray_path, b"P5\n1 1\n255\n\x80").unwrap();

    combine_tiff_pages(
        &[color_path.clone(), gray_rgb_path.clone(), gray_path.clone()],
        &output_path,
        1_000_000,
        10,
        Some(300),
    )
    .unwrap();

    let file = File::open(&output_path).unwrap();
    let mut decoder = Decoder::new(BufReader::new(file)).unwrap();
    assert_next_page(
        &mut decoder,
        TiffColorType::RGB(8),
        &[255, 0, 0, 0, 255, 0],
        300.0,
    );
    decoder.next_image().unwrap();
    assert_next_page(&mut decoder, TiffColorType::Gray(8), &[16, 240], 300.0);
    decoder.next_image().unwrap();
    assert_next_page(&mut decoder, TiffColorType::Gray(8), &[128], 300.0);
    assert!(!decoder.more_images());

    let _ = fs::remove_file(color_path);
    let _ = fs::remove_file(gray_rgb_path);
    let _ = fs::remove_file(gray_path);
    let _ = fs::remove_file(output_path);
}

const BILEVEL_FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bilevel-tiff");

#[test]
fn bilevel_tiff_frames_keep_their_pixels_polarity_and_orientation() {
    // Each fixture was written by libtiff or ImageMagick and decodes there
    // to the listed patterns; see the fixtures' README.
    for (fixture, expected) in [
        ("g4.tif", &["expected-1.pbm"][..]),
        ("g4-fillorder2.tif", &["expected-1.pbm"]),
        ("g4-minisblack.tif", &["expected-1.pbm"]),
        ("g3-1d.tif", &["expected-1.pbm"]),
        ("g3-2d.tif", &["expected-1.pbm"]),
        ("g3-2d-fax-dpi.tif", &["expected-1.pbm"]),
        ("modified-huffman.tif", &["expected-1.pbm"]),
        ("packbits.tif", &["expected-1.pbm"]),
        ("none-minisblack.tif", &["expected-1.pbm"]),
        ("g4-2frames.tif", &["expected-1.pbm", "expected-2.pbm"]),
        ("g4-orient6.tif", &["expected-1-orient6.pbm"]),
    ] {
        let bytes = fs::read(format!("{BILEVEL_FIXTURES}/{fixture}")).unwrap();
        let mut decoder = Decoder::new(Cursor::new(bytes)).unwrap();
        for (frame, expected) in expected.iter().enumerate() {
            if frame > 0 {
                decoder.next_image().unwrap();
            }
            assert_eq!(decoder.colortype().unwrap(), TiffColorType::Gray(1));
            let (width, height) = decoder.dimensions().unwrap();
            let orientation = read_tiff_orientation(&mut decoder);
            let image = orient_tiff_bilevel(
                read_tiff_bilevel_frame(&mut decoder, width, height).unwrap(),
                orientation,
            )
            .unwrap();
            let expected = crate::netpbm::parse_pbm_p4(
                &fs::read(format!("{BILEVEL_FIXTURES}/{expected}")).unwrap(),
                1_000_000,
            )
            .unwrap();
            assert_eq!(
                (image.width, image.height),
                (expected.width, expected.height),
                "{fixture} frame {frame}"
            );
            for y in 0..image.height as usize {
                for x in 0..image.width as usize {
                    let black = |pbm: &PbmP4Image| {
                        pbm.bitmap[y * pbm.row_stride + x / 8] & (0x80 >> (x % 8)) != 0
                    };
                    assert_eq!(
                        black(&image),
                        black(&expected),
                        "{fixture} frame {frame} pixel ({x}, {y})"
                    );
                }
            }
        }
        assert!(!decoder.more_images(), "{fixture} has extra frames");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn the_largest_exported_one_bit_page_combines_again() {
    // `EXPORT_STRIP_MAX_PIXELS` of the engine's image export.
    assert!(
        frame_pixel_limit(TiffColorType::Gray(1), crate::DEFAULT_MAX_IMAGE_PIXELS) >= 256_000_000
    );
}

#[test]
fn bilevel_tiff_frames_become_bilevel_pdf_pages_at_their_resolution() {
    let frames = fs::read(format!("{BILEVEL_FIXTURES}/g4-2frames.tif")).unwrap();
    let fax = fs::read(format!("{BILEVEL_FIXTURES}/g3-2d-fax-dpi.tif")).unwrap();
    let pdf = crate::write_pdf(
        Vec::new(),
        [&frames, &fax].map(|data| crate::PageSpec::Image {
            page_size: None,
            placement: None,
            rotation_degrees: 0,
            image: crate::ImageSpec {
                source: crate::InputSource::Bytes {
                    file_name: "scan.tif",
                    data,
                },
                compression: crate::ImageCompression::Auto,
                processing: crate::ImageProcessing::None,
                size_guardrail: None,
            },
            frames: crate::FramePolicy::All,
        }),
        &crate::PdfBuildOptions::default(),
        |_| {},
    )
    .unwrap();
    let text = String::from_utf8_lossy(&pdf);

    assert!(text.contains("/Count 3"));
    assert_eq!(text.matches("/BitsPerComponent 1").count(), 3);
    // 61x40 pixels at 300 dpi, then at 204 x 98 dpi.
    assert_eq!(text.matches("/MediaBox [0 0 14.6400 9.6000]").count(), 2);
    assert!(text.contains("/MediaBox [0 0 21.5294 29.3878]"));
}

#[test]
fn corrupt_ccitt_strips_are_rejected() {
    let mut bytes = fs::read(format!("{BILEVEL_FIXTURES}/g3-2d.tif")).unwrap();
    let mut decoder = Decoder::new(Cursor::new(bytes.clone())).unwrap();
    let offset = decoder.get_tag_u64_vec(Tag::StripOffsets).unwrap()[0] as usize;
    let count = decoder.get_tag_u64_vec(Tag::StripByteCounts).unwrap()[0] as usize;
    bytes[offset..offset + count].fill(0xff);

    assert!(visit_tiff_pdf_pages_from_bytes(&bytes, 1_000_000, None, 10, |_| Ok(())).is_err());
}

#[test]
fn keeps_existing_tiff_and_cleans_temporary_on_late_failure() {
    let valid_path = temp_tiff_path("atomic-valid");
    let invalid_path = temp_tiff_path("atomic-invalid");
    let output_path = temp_tiff_path("atomic-output");
    write_tiff::<colortype::RGB8>(&valid_path, 1, 1, &[255, 0, 0], 72);
    fs::write(&invalid_path, b"invalid tiff").unwrap();
    fs::write(&output_path, b"existing-tiff-output").unwrap();

    let result = combine_tiff_pages(
        &[valid_path.clone(), invalid_path.clone()],
        &output_path,
        1_000_000,
        10,
        None,
    );

    assert!(result.is_err());
    assert_eq!(fs::read(&output_path).unwrap(), b"existing-tiff-output");
    assert_no_sibling_temporary(&output_path);
    let _ = fs::remove_file(valid_path);
    let _ = fs::remove_file(invalid_path);
    let _ = fs::remove_file(output_path);
}

fn temp_tiff_path(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    env::temp_dir().join(format!(
        "evb-pdf-image-combine-{label}-{}-{nanos}.tiff",
        process::id()
    ))
}

#[test]
fn unequal_axis_resolution_sizes_gray_and_rgb_pages_per_axis() {
    // 600 x 600 pixels at 300 x 150 dpi is 144 x 288 pt. Orientation 6
    // displays the same frame turned, so its page is 288 x 144 pt.
    for (orientation, media_box) in [
        (1, "/MediaBox [0 0 144.0000 288.0000]"),
        (6, "/MediaBox [0 0 288.0000 144.0000]"),
    ] {
        let gray = tiff_with_axes::<colortype::Gray8>(&vec![128; 600 * 600], 600, 600, orientation);
        let rgb =
            tiff_with_axes::<colortype::RGB8>(&vec![128; 600 * 600 * 3], 600, 600, orientation);
        for data in [gray, rgb] {
            let pdf = crate::write_pdf(
                Vec::new(),
                [crate::PageSpec::Image {
                    page_size: None,
                    placement: None,
                    rotation_degrees: 0,
                    image: crate::ImageSpec {
                        source: crate::InputSource::Bytes {
                            file_name: "scan.tif",
                            data: &data,
                        },
                        compression: crate::ImageCompression::Auto,
                        processing: crate::ImageProcessing::None,
                        size_guardrail: None,
                    },
                    frames: crate::FramePolicy::All,
                }],
                &crate::PdfBuildOptions::default(),
                |_| {},
            )
            .unwrap();
            let text = String::from_utf8_lossy(&pdf);
            assert!(
                text.contains(media_box),
                "orientation {orientation}: {media_box} missing"
            );
        }
    }
}

fn tiff_with_axes<C: ColorType<Inner = u8>>(
    pixels: &[u8],
    width: u32,
    height: u32,
    orientation: u16,
) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut bytes).unwrap();
    let mut image = encoder.new_image::<C>(width, height).unwrap();
    image.resolution_unit(ResolutionUnit::Inch);
    image.x_resolution(Rational { n: 300, d: 1 });
    image.y_resolution(Rational { n: 150, d: 1 });
    image
        .encoder()
        .write_tag(Tag::Orientation, orientation)
        .unwrap();
    image.write_data(pixels).unwrap();
    bytes.into_inner()
}

#[test]
fn export_displays_gray_and_rgb_frames_in_each_orientation() {
    // The source frame is 3 x 2 pixels at 300 x 150 dpi, numbered 1 to 6 by
    // row. `order` lists those numbers as the displayed frame shows them.
    // Orientations 5 to 8 turn the frame sideways: a 2 x 3 page at 150 x 300 dpi.
    let cases = [
        (1, 3, 2, vec![1, 2, 3, 4, 5, 6]),
        (2, 3, 2, vec![3, 2, 1, 6, 5, 4]),
        (3, 3, 2, vec![6, 5, 4, 3, 2, 1]),
        (4, 3, 2, vec![4, 5, 6, 1, 2, 3]),
        (5, 2, 3, vec![1, 4, 2, 5, 3, 6]),
        (6, 2, 3, vec![4, 1, 5, 2, 6, 3]),
        (7, 2, 3, vec![6, 3, 5, 2, 4, 1]),
        (8, 2, 3, vec![3, 6, 2, 5, 1, 4]),
    ];
    for (orientation, width, height, order) in cases {
        let (dpi_x, dpi_y) = if (5..=8).contains(&orientation) {
            (150.0, 300.0)
        } else {
            (300.0, 150.0)
        };
        let gray: Vec<u8> = (1..=6).collect();
        let rgb: Vec<u8> = gray.iter().flat_map(|&v| [v, 2 * v, 3 * v]).collect();
        let expected_rgb: Vec<u8> = order.iter().flat_map(|&v| [v, 2 * v, 3 * v]).collect();
        for (color_type, source, expected) in [
            (TiffColorType::Gray(8), gray, order),
            (TiffColorType::RGB(8), rgb, expected_rgb),
        ] {
            let input_path = temp_tiff_path("export-orientation-input");
            let output_path = temp_tiff_path("export-orientation-output");
            let input = match color_type {
                TiffColorType::RGB(8) => {
                    tiff_with_axes::<colortype::RGB8>(&source, 3, 2, orientation)
                }
                _ => tiff_with_axes::<colortype::Gray8>(&source, 3, 2, orientation),
            };
            fs::write(&input_path, input).unwrap();
            combine_tiff_pages(
                std::slice::from_ref(&input_path),
                &output_path,
                1_000_000,
                10,
                None,
            )
            .unwrap();

            let mut decoder =
                Decoder::new(BufReader::new(File::open(&output_path).unwrap())).unwrap();
            assert_eq!(
                decoder.dimensions().unwrap(),
                (width, height),
                "orientation {orientation} {color_type:?}"
            );
            assert_eq!(decoder.colortype().unwrap(), color_type);
            // Test fixture: tiny synthetic TIFF produced by `combine_tiff_pages`.
            #[allow(clippy::disallowed_methods)]
            let decoded = decoder.read_image().unwrap();
            assert_eq!(
                decode_u8(decoded),
                expected,
                "orientation {orientation} {color_type:?}"
            );
            assert_eq!(read_resolution_tag(&mut decoder, Tag::XResolution), dpi_x);
            assert_eq!(read_resolution_tag(&mut decoder, Tag::YResolution), dpi_y);

            let _ = fs::remove_file(input_path);
            let _ = fs::remove_file(output_path);
        }
    }
}

#[test]
fn an_axis_resolution_below_one_dpi_takes_the_other_axis() {
    let dpi_axes = |x: Rational, y: Rational| {
        let mut bytes = std::io::Cursor::new(Vec::new());
        let mut encoder = TiffEncoder::new(&mut bytes).unwrap();
        let mut image = encoder.new_image::<colortype::Gray8>(1, 1).unwrap();
        image.resolution_unit(ResolutionUnit::Inch);
        image.x_resolution(x);
        image.y_resolution(y);
        image.write_data(&[0]).unwrap();
        let mut decoder = Decoder::new(std::io::Cursor::new(bytes.into_inner())).unwrap();
        read_tiff_dpi_axes(&mut decoder)
    };
    let below_one = || Rational { n: 2, d: 5 };

    assert_eq!(
        dpi_axes(Rational { n: 300, d: 1 }, below_one()),
        Some((300, 300))
    );
    assert_eq!(
        dpi_axes(below_one(), Rational { n: 200, d: 1 }),
        Some((200, 200))
    );
    assert_eq!(dpi_axes(below_one(), below_one()), None);
    assert_eq!(
        dpi_axes(Rational { n: 204, d: 1 }, Rational { n: 98, d: 1 }),
        Some((204, 98))
    );
}

fn write_tiff<C: ColorType<Inner = u8>>(
    path: &Path,
    width: u32,
    height: u32,
    pixels: &[u8],
    dpi: u32,
) {
    let file = File::create(path).unwrap();
    let mut encoder = TiffEncoder::new(BufWriter::new(file)).unwrap();
    let mut image = encoder.new_image::<C>(width, height).unwrap();
    image.resolution(ResolutionUnit::Inch, Rational { n: dpi, d: 1 });
    image.write_data(pixels).unwrap();
}

fn assert_next_page<R: Read + Seek>(
    decoder: &mut Decoder<R>,
    color_type: TiffColorType,
    pixels: &[u8],
    dpi: f64,
) {
    assert_eq!(decoder.colortype().unwrap(), color_type);
    assert_eq!(
        decoder.find_tag_unsigned::<u16>(Tag::Compression).unwrap(),
        Some(8),
        "exported pages are Adobe Deflate compressed"
    );
    // Test fixture: tiny synthetic TIFF asserted by `assert_next_page`.
    #[allow(clippy::disallowed_methods)]
    let decoded = decoder.read_image().unwrap();
    assert_eq!(decode_u8(decoded), pixels);
    assert_eq!(
        decoder
            .find_tag_unsigned::<u16>(Tag::ResolutionUnit)
            .unwrap(),
        Some(2)
    );
    assert_eq!(
        tiff_resolution_value_to_f64(decoder.find_tag(Tag::XResolution).unwrap().unwrap()),
        Some(dpi)
    );
}

fn decode_u8(decoded: DecodingResult) -> Vec<u8> {
    match decoded {
        DecodingResult::U8(pixels) => pixels,
        _ => panic!("expected u8 pixels"),
    }
}

fn assert_no_sibling_temporary(output_path: &Path) {
    let marker = format!(
        ".{}.evb-tmp-",
        output_path.file_name().unwrap().to_string_lossy()
    );
    let leftovers: Vec<_> = fs::read_dir(output_path.parent().unwrap())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&marker))
        .collect();
    assert!(leftovers.is_empty(), "temporary output was not cleaned");
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn incompressible_gray8_tiff_reservation_covers_predictor_and_filter_row() {
    const WIDTH: u32 = 512;
    const HEIGHT: u32 = 512;
    let decoded_bytes = u64::from(WIDTH) * u64::from(HEIGHT);
    let filter_row_bytes = u64::from(WIDTH) + 1;

    let mut state = 0x51a7_3c19u32;
    let mut pixels = Vec::with_capacity(decoded_bytes as usize);
    for _ in 0..decoded_bytes {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        pixels.push((state & 0xff) as u8);
    }

    let tiff_bytes = tiff_with_axes::<colortype::Gray8>(&pixels, WIDTH, HEIGHT, 1);

    let budget = crate::PipelineBudget::new(4, 16 * 1024 * 1024);
    let mut reservation = budget.empty_reservation(0);
    let mut actual_stream_len = 0u64;
    let mut actual_stream_capacity = 0u64;
    let pages = visit_tiff_pdf_pages_from_bytes_budgeted(
        &tiff_bytes,
        crate::DEFAULT_MAX_IMAGE_PIXELS,
        None,
        16,
        Some(TiffBudget::Page(&mut reservation)),
        |page| {
            match &page.payload {
                ImagePayload::RawFlate { data, .. } => {
                    actual_stream_len = data.len() as u64;
                    actual_stream_capacity = data.capacity() as u64;
                }
                _ => panic!("expected RawFlate payload for Gray8 TIFF"),
            }
            assert_eq!(page.payload_bytes(), actual_stream_capacity);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(pages, 1);
    // Incompressible 512x512 Gray8 with 1-byte Up-filter predictor per row
    // produces a Flate stream > 262,144 + 512 = 262,656 bytes.
    assert!(
        actual_stream_len > decoded_bytes + u64::from(HEIGHT),
        "expected incompressible Gray8 stream > {}, got {actual_stream_len}",
        decoded_bytes + u64::from(HEIGHT)
    );

    // Growing `Vec` capacity during Flate encoding doubles past 256 KiB to
    // >= 524,480 bytes before `shrink_to_fit()` reclaims the slack.
    let peak_encoder_capacity = actual_stream_len.next_power_of_two().max(524_480);
    let actual_peak = decoded_bytes + filter_row_bytes + peak_encoder_capacity;
    let initial_reservation = budget.metrics().peak_in_flight_bytes;
    assert!(
        initial_reservation >= actual_peak,
        "initial reservation {initial_reservation} < decoded ({decoded_bytes}) + filter_row ({filter_row_bytes}) + peak_encoder_capacity ({peak_encoder_capacity}) = {actual_peak}"
    );
    assert!(
        reservation.held_bytes() >= actual_stream_capacity,
        "retained reservation {} < actual stream capacity {}",
        reservation.held_bytes(),
        actual_stream_capacity
    );

    let retained_upper =
        estimate_tiff_pdf_encoded_stream_upper_bound(WIDTH, HEIGHT, TiffColorType::Gray(8), 1);
    assert!(
        retained_upper >= actual_stream_capacity,
        "retained stream upper bound {retained_upper} < actual stream capacity {actual_stream_capacity}"
    );

    // Multi-frame probe must also add the full retained first-frame stream
    // upper bound (not peak/2) to the second frame's peak.
    let mut two_frame_tiff = Vec::new();
    {
        let mut encoder = TiffEncoder::new(Cursor::new(&mut two_frame_tiff)).unwrap();
        encoder
            .write_image::<colortype::Gray8>(WIDTH, HEIGHT, &pixels)
            .unwrap();
        encoder
            .write_image::<colortype::Gray8>(WIDTH, HEIGHT, &pixels)
            .unwrap();
    }
    let probed_two_frame_peak =
        probe_tiff_pdf_peak_bytes_from_bytes(&two_frame_tiff, crate::DEFAULT_MAX_IMAGE_PIXELS, 16);
    let single_frame_peak =
        estimate_tiff_pdf_frame_peak_bytes(WIDTH, HEIGHT, TiffColorType::Gray(8), 1);
    assert!(
        probed_two_frame_peak >= actual_stream_capacity + single_frame_peak,
        "two-frame probe {probed_two_frame_peak} < retained ({actual_stream_capacity}) + second_peak ({single_frame_peak})"
    );
}

#[cfg(not(target_family = "wasm"))]
fn build_uncompressed_bilevel_tiff(
    width: u32,
    height: u32,
    orientation: u16,
    packed_bitmap: &[u8],
) -> Vec<u8> {
    let strip_offset = 8u32;
    let strip_len = packed_bitmap.len() as u32;
    let ifd_offset = strip_offset + strip_len;
    let mut tiff_bytes = Vec::with_capacity(ifd_offset as usize + 126);
    tiff_bytes.extend_from_slice(b"II");
    tiff_bytes.extend_from_slice(&42u16.to_le_bytes());
    tiff_bytes.extend_from_slice(&ifd_offset.to_le_bytes());
    tiff_bytes.extend_from_slice(packed_bitmap);

    let entries: [(u16, u16, u32, u32); 10] = [
        (256, 4, 1, width),                  // ImageWidth
        (257, 4, 1, height),                 // ImageLength
        (258, 3, 1, 1),                      // BitsPerSample = 1
        (259, 3, 1, 1),                      // Compression = None
        (262, 3, 1, 1),                      // PhotometricInterpretation = BlackIsZero
        (273, 4, 1, strip_offset),           // StripOffsets
        (274, 3, 1, u32::from(orientation)), // Orientation
        (277, 3, 1, 1),                      // SamplesPerPixel = 1
        (278, 4, 1, height),                 // RowsPerStrip
        (279, 4, 1, strip_len),              // StripByteCounts
    ];
    tiff_bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, field_type, count, value) in entries {
        tiff_bytes.extend_from_slice(&tag.to_le_bytes());
        tiff_bytes.extend_from_slice(&field_type.to_le_bytes());
        tiff_bytes.extend_from_slice(&count.to_le_bytes());
        tiff_bytes.extend_from_slice(&value.to_le_bytes());
    }
    tiff_bytes.extend_from_slice(&0u32.to_le_bytes());
    tiff_bytes
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn rotated_bilevel_tiff_reservation_covers_swapped_stride_and_encoded_stream() {
    const WIDTH: u32 = 8_192;
    const HEIGHT: u32 = 1;
    // Source 8192x1 packs into 1,024 bytes; rotated 1x8192 (orientation 6)
    // packs into 8,192 bytes (1 byte/row * 8,192 rows) => 9,216 bytes coexisting.
    let packed_row: Vec<u8> = (0..1_024usize)
        .map(|index| ((index.wrapping_mul(73) ^ (index >> 2)) & 0xff) as u8)
        .collect();
    let tiff_bytes = build_uncompressed_bilevel_tiff(WIDTH, HEIGHT, 6, &packed_row);

    let budget = crate::PipelineBudget::new(4, 16 * 1024 * 1024);
    let mut reservation = budget.empty_reservation(0);
    let mut encoded_stream_bytes = 0u64;
    let pages = visit_tiff_pdf_pages_from_bytes_budgeted(
        &tiff_bytes,
        crate::DEFAULT_MAX_IMAGE_PIXELS,
        None,
        16,
        Some(TiffBudget::Page(&mut reservation)),
        |page| {
            assert_eq!((page.width, page.height), (HEIGHT, WIDTH));
            encoded_stream_bytes = page.payload_bytes();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(pages, 1);

    let expected_min = 9_216u64 + encoded_stream_bytes;
    let initial_reservation = budget.metrics().peak_in_flight_bytes;
    assert!(
        initial_reservation >= expected_min,
        "rotated 8192x1 bilevel reservation {initial_reservation} < 9,216 + encoded_stream ({encoded_stream_bytes}) = {expected_min}"
    );
    assert_eq!(
        reservation.held_bytes(),
        encoded_stream_bytes,
        "post-encode reservation must shrink to retained bilevel stream size"
    );

    let probed_peak =
        probe_tiff_pdf_peak_bytes_from_bytes(&tiff_bytes, crate::DEFAULT_MAX_IMAGE_PIXELS, 16);
    assert!(
        probed_peak >= expected_min,
        "probed rotated bilevel peak {probed_peak} < {expected_min}"
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn rotated_4x8192_bilevel_tiff_reservation_covers_encoding_candidates_peak() {
    const WIDTH: u32 = 4;
    const HEIGHT: u32 = 8_192;
    // Source 4x8192 packs into 8,192 bytes (1 byte/row * 8,192 rows);
    // orientation 6 rotates to 8,192x4 (4,096 bytes), where `encode_mask_payload`
    // holds the oriented bitmap + JBIG2 + Flate + CCITT G4 candidates
    // simultaneously (>= 21,868 bytes).
    let mut state = 0x7f4a_7c15u32;
    let packed_bitmap: Vec<u8> = (0..8_192usize)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state as u8) & 0xf0
        })
        .collect();
    let tiff_bytes = build_uncompressed_bilevel_tiff(WIDTH, HEIGHT, 6, &packed_bitmap);

    let budget = crate::PipelineBudget::new(4, 16 * 1024 * 1024);
    let mut reservation = budget.empty_reservation(0);
    let mut retained_bytes = 0u64;
    let pages = visit_tiff_pdf_pages_from_bytes_budgeted(
        &tiff_bytes,
        crate::DEFAULT_MAX_IMAGE_PIXELS,
        None,
        16,
        Some(TiffBudget::Page(&mut reservation)),
        |page| {
            assert_eq!((page.width, page.height), (HEIGHT, WIDTH));
            retained_bytes = page.payload_bytes();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(pages, 1);

    let initial_reservation = budget.metrics().peak_in_flight_bytes;
    assert!(
        initial_reservation >= 21_868,
        "4x8192 orientation-6 bilevel reservation {initial_reservation} < 21,868 candidate coexistence peak"
    );
    assert_eq!(reservation.held_bytes(), retained_bytes);

    let probed_peak =
        probe_tiff_pdf_peak_bytes_from_bytes(&tiff_bytes, crate::DEFAULT_MAX_IMAGE_PIXELS, 16);
    assert!(
        probed_peak >= 21_868,
        "probed 4x8192 orientation-6 bilevel peak {probed_peak} < 21,868"
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn rotated_2x8192_checkerboard_bilevel_tiff_covers_group4_transition_and_output_buffers() {
    const WIDTH: u32 = 2;
    const HEIGHT: u32 = 8_192;
    // Alternating checkerboard in 2x8192 (orientation 6 -> 8192x2):
    // row y=0..8192 alternates 0b1000_0000 and 0b0100_0000 so the rotated
    // 8,192x2 rows alternate every pixel, forcing `fax::Encoder` to grow both
    // `reference` and `current` `Vec<u32>` buffers to 8,192 * 4 = 32,768 bytes
    // each (65,536 bytes) alongside a 16,384-byte `VecWriter` output buffer
    // (81,920 bytes total for Group 4 alone).
    let packed_bitmap: Vec<u8> = (0..HEIGHT as usize)
        .map(|y| if y % 2 == 0 { 0b1000_0000 } else { 0b0100_0000 })
        .collect();
    let tiff_bytes = build_uncompressed_bilevel_tiff(WIDTH, HEIGHT, 6, &packed_bitmap);

    // Measure the exact peak reservation through `visit_tiff_pdf_pages_from_bytes_budgeted`.
    let group4_measured_peak = 32_768u64 * 2 + 16_384;
    let budget = crate::PipelineBudget::new(4, 16 * 1024 * 1024);
    let mut reservation = budget.empty_reservation(0);
    let mut retained_bytes = 0u64;
    let pages = visit_tiff_pdf_pages_from_bytes_budgeted(
        &tiff_bytes,
        crate::DEFAULT_MAX_IMAGE_PIXELS,
        None,
        16,
        Some(TiffBudget::Page(&mut reservation)),
        |page| {
            assert_eq!((page.width, page.height), (HEIGHT, WIDTH));
            retained_bytes = page.payload_bytes();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(pages, 1);

    let initial_reservation = budget.metrics().peak_in_flight_bytes;
    assert!(
        initial_reservation >= group4_measured_peak,
        "2x8192 orientation-6 checkerboard reservation {initial_reservation} < Group 4 measured peak {group4_measured_peak}"
    );
    assert_eq!(reservation.held_bytes(), retained_bytes);

    // Also verify end-to-end `write_pdf_impl` in both `FramePolicy::All` and
    // `FramePolicy::ExactlyOne` modes reserves >= Group 4 measured peak.
    for frames in [crate::FramePolicy::All, crate::FramePolicy::ExactlyOne] {
        let (pdf, metrics) = crate::write_pdf_impl(
            Vec::new(),
            [crate::PageSpec::Image {
                page_size: None,
                placement: None,
                rotation_degrees: 0,
                image: crate::ImageSpec {
                    source: crate::InputSource::Bytes {
                        file_name: "checkerboard-2x8192.tif",
                        data: &tiff_bytes,
                    },
                    compression: crate::ImageCompression::Auto,
                    processing: crate::ImageProcessing::None,
                    size_guardrail: None,
                },
                frames,
            }],
            &crate::PdfBuildOptions {
                worker_threads: 2,
                max_in_flight_bytes: 16 * 1024 * 1024,
                ..crate::PdfBuildOptions::default()
            },
            |_| {},
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&pdf).contains("/Width 8192 /Height 2"));
        assert!(
            metrics.peak_in_flight_bytes >= group4_measured_peak,
            "frames={frames:?} peak_in_flight_bytes={} < Group 4 measured peak {group4_measured_peak}",
            metrics.peak_in_flight_bytes
        );
    }

    // Also verify a Group-4-dominant fixture (64x8192 orientation 6 -> 8192x64)
    // where CCITT Group 4's transition + output buffers strictly exceed the
    // Flate sub-phase peak (including the 416 KiB Flate encoder allowance),
    // ensuring this test fails if Group 4 accounting is ever removed.
    const G4_DOMINANT_WIDTH: u32 = 64;
    const G4_DOMINANT_HEIGHT: u32 = 8_192;
    let dst_bitmap_bytes = u64::from(G4_DOMINANT_HEIGHT)
        .div_ceil(8)
        .saturating_mul(u64::from(G4_DOMINANT_WIDTH));
    let jbig2_retained_upper = dst_bitmap_bytes.saturating_mul(2).saturating_add(256);
    let encoded_upper = estimate_tiff_pdf_encoded_stream_upper_bound(
        G4_DOMINANT_WIDTH,
        G4_DOMINANT_HEIGHT,
        TiffColorType::Gray(1),
        6,
    );
    let flate_subphase_peak = dst_bitmap_bytes
        .saturating_add(jbig2_retained_upper)
        .saturating_add(FLATE_ENCODER_FIXED_OVERHEAD_BYTES)
        .saturating_add(encoded_upper.saturating_mul(2));
    let g4_dominant_estimate = estimate_tiff_pdf_frame_peak_bytes(
        G4_DOMINANT_WIDTH,
        G4_DOMINANT_HEIGHT,
        TiffColorType::Gray(1),
        6,
    );
    assert!(
        g4_dominant_estimate > flate_subphase_peak,
        "64x8192 Group 4 estimate ({g4_dominant_estimate}) must strictly dominate Flate sub-phase peak ({flate_subphase_peak})"
    );
    let row_bytes = (G4_DOMINANT_WIDTH as usize).div_ceil(8);
    let mut g4_dominant_bitmap = Vec::with_capacity(row_bytes * G4_DOMINANT_HEIGHT as usize);
    for y in 0..G4_DOMINANT_HEIGHT as usize {
        let byte = if y % 2 == 0 { 0xAA } else { 0x55 };
        g4_dominant_bitmap.extend(std::iter::repeat_n(byte, row_bytes));
    }
    let g4_dominant_tiff = build_uncompressed_bilevel_tiff(
        G4_DOMINANT_WIDTH,
        G4_DOMINANT_HEIGHT,
        6,
        &g4_dominant_bitmap,
    );
    let g4_budget = crate::PipelineBudget::new(4, 16 * 1024 * 1024);
    let mut g4_reservation = g4_budget.empty_reservation(0);
    let g4_pages = visit_tiff_pdf_pages_from_bytes_budgeted(
        &g4_dominant_tiff,
        crate::DEFAULT_MAX_IMAGE_PIXELS,
        None,
        16,
        Some(TiffBudget::Page(&mut g4_reservation)),
        |page| {
            assert_eq!(
                (page.width, page.height),
                (G4_DOMINANT_HEIGHT, G4_DOMINANT_WIDTH)
            );
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(g4_pages, 1);
    assert!(
        g4_budget.metrics().peak_in_flight_bytes == g4_dominant_estimate
            && g4_budget.metrics().peak_in_flight_bytes > flate_subphase_peak,
        "64x8192 Group 4 reservation {} must match Group 4 estimate ({g4_dominant_estimate}) and exceed Flate sub-phase peak ({flate_subphase_peak})",
        g4_budget.metrics().peak_in_flight_bytes
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn tiny_gray8_tiff_estimate_accounts_for_flate2_staging_and_zlib_backend_state() {
    use std::sync::mpsc;
    use std::time::Duration;

    const MEASURED_FLATE_ENCODER_FLOOR: u64 = 412_736;
    let estimate = estimate_tiff_pdf_frame_peak_bytes(1, 1, TiffColorType::Gray(8), 1);
    assert!(
        estimate >= MEASURED_FLATE_ENCODER_FLOOR,
        "1x1 Gray8 TIFF estimate {estimate} must cover flate2 staging + zlib-rs backend state (>= {MEASURED_FLATE_ENCODER_FLOOR})"
    );

    let tiff_bytes = tiff_with_axes::<colortype::Gray8>(&[0x42], 1, 1, 1);
    let probed =
        probe_tiff_pdf_peak_bytes_from_bytes(&tiff_bytes, crate::DEFAULT_MAX_IMAGE_PIXELS, 16);
    assert!(
        probed >= MEASURED_FLATE_ENCODER_FLOOR,
        "1x1 Gray8 TIFF probed peak {probed} must cover flate2 staging + zlib-rs backend state (>= {MEASURED_FLATE_ENCODER_FLOOR})"
    );

    // Under a 64 KiB cap, a 1x1 Gray8 TIFF must trigger oversized-page
    // exclusivity (blocking while another reservation is active rather than
    // admitting concurrently).
    let budget = crate::PipelineBudget::new(4, 64 * 1024);
    let done = std::sync::atomic::AtomicBool::new(false);
    let (done_tx, done_rx) = mpsc::channel();
    let (blocked, finished_early, outcome) = std::thread::scope(|scope| {
        let hold = budget.reserve_standalone_bytes(0, 1024).unwrap();
        let budget = &budget;
        let tiff_bytes = &tiff_bytes;
        let done = &done;
        scope.spawn(move || {
            let result = visit_tiff_pdf_pages_from_bytes_budgeted(
                tiff_bytes,
                crate::DEFAULT_MAX_IMAGE_PIXELS,
                None,
                16,
                Some(TiffBudget::Standalone(budget, 1)),
                |_| Ok(()),
            )
            .map_err(|error| error.to_string());
            done.store(true, std::sync::atomic::Ordering::Release);
            budget.notify_test_waiters();
            let _ = done_tx.send(result);
        });

        let blocked = budget.wait_for_blocked_byte_waiter(done, Duration::from_secs(30));
        let early = done_rx.try_recv().ok();
        let finished_early = early.is_some();
        drop(hold);
        let outcome = early.or_else(|| done_rx.recv_timeout(Duration::from_secs(30)).ok());
        if outcome.is_none() {
            // Wake the still-blocked worker so the scope can join it and the
            // timeout is reported instead of hanging.
            budget.abort();
        }
        (blocked, finished_early, outcome)
    });
    assert!(
        blocked && !finished_early,
        "1x1 Gray8 TIFF must wait for oversized-page exclusivity under a 64 KiB budget"
    );
    let pages = outcome
        .expect("1x1 Gray8 TIFF must proceed exclusively once active bytes drop to 0")
        .expect("1x1 Gray8 TIFF conversion failed");
    assert_eq!(pages, 1);
    assert_eq!(
        budget.metrics().peak_in_flight_bytes,
        estimate,
        "oversized 1x1 Gray8 TIFF must never overlap with the 1 KiB sibling reservation"
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn unsupported_tiff_sample_types_are_rejected_before_decoding_the_raster() {
    let mut gray64 = Vec::new();
    {
        let mut encoder = TiffEncoder::new(Cursor::new(&mut gray64)).unwrap();
        encoder
            .write_image::<colortype::Gray64>(4, 4, &[7u64; 16])
            .unwrap();
    }
    let budget = crate::PipelineBudget::new(4, 16 * 1024 * 1024);
    let mut reservation = budget.empty_reservation(0);
    let error = visit_tiff_pdf_pages_from_bytes_budgeted(
        &gray64,
        crate::DEFAULT_MAX_IMAGE_PIXELS,
        None,
        16,
        Some(TiffBudget::Page(&mut reservation)),
        |_| panic!("an unsupported frame must not reach the writer"),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("Only 8-bit TIFF samples")
            && error.to_string().contains("Gray(64)"),
        "unexpected error: {error}"
    );
    assert_eq!(
        budget.metrics().peak_in_flight_bytes,
        0,
        "the frame was admitted for decoding before its sample type was checked"
    );

    // Signed 8-bit gray has the accepted bit depth but decodes to I8.
    let mut signed = Vec::new();
    {
        let mut encoder = TiffEncoder::new(Cursor::new(&mut signed)).unwrap();
        encoder
            .write_image::<colortype::GrayI8>(2, 2, &[1i8, -1, 2, -2])
            .unwrap();
    }
    let error =
        visit_tiff_pdf_pages_from_bytes(&signed, crate::DEFAULT_MAX_IMAGE_PIXELS, None, 16, |_| {
            panic!("a signed frame must not reach the writer")
        })
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Only unsigned 8-bit TIFF samples"),
        "unexpected error: {error}"
    );
}

fn inflate_up_filtered(data: &[u8], width: usize, height: usize, channels: usize) -> Vec<u8> {
    use flate2::read::ZlibDecoder;
    let mut inflated = Vec::new();
    ZlibDecoder::new(data).read_to_end(&mut inflated).unwrap();
    let row_bytes = width * channels;
    assert_eq!(inflated.len(), height * (row_bytes + 1));
    let mut pixels = vec![0u8; height * row_bytes];
    for y in 0..height {
        let src_offset = y * (row_bytes + 1);
        assert_eq!(inflated[src_offset], 2, "expected PNG Up predictor");
        let dst_offset = y * row_bytes;
        for x in 0..row_bytes {
            let up = if y == 0 {
                0
            } else {
                pixels[dst_offset - row_bytes + x]
            };
            pixels[dst_offset + x] = inflated[src_offset + 1 + x].wrapping_add(up);
        }
    }
    pixels
}

fn encode_rgba_tiff_with_tags(
    width: u32,
    height: u32,
    extra_samples: Option<&[u16]>,
    orientation: u16,
    pixels: &[u8],
) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut bytes).unwrap();
    let mut image = encoder
        .new_image::<colortype::RGBA8>(width, height)
        .unwrap();
    if let Some(samples) = extra_samples {
        image
            .encoder()
            .write_tag(Tag::ExtraSamples, samples)
            .unwrap();
    }
    image
        .encoder()
        .write_tag(Tag::Orientation, orientation)
        .unwrap();
    image.write_data(pixels).unwrap();
    bytes.into_inner()
}

#[allow(clippy::too_many_arguments)]
fn encode_directory_tiff(
    width: u32,
    height: u32,
    compression: u16,
    photometric: u16,
    samples_per_pixel: u16,
    extra_samples: &[u16],
    planar: bool,
    strips: &[&[u8]],
) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut bytes).unwrap();
    let mut dir = encoder.image_directory().unwrap();
    let mut offsets = Vec::with_capacity(strips.len());
    let mut counts = Vec::with_capacity(strips.len());
    for strip in strips {
        offsets.push(u32::try_from(dir.write_data(*strip).unwrap()).unwrap());
        counts.push(u32::try_from(strip.len()).unwrap());
    }
    dir.write_tag(Tag::ImageWidth, width).unwrap();
    dir.write_tag(Tag::ImageLength, height).unwrap();
    dir.write_tag(
        Tag::BitsPerSample,
        &vec![8u16; usize::from(samples_per_pixel)][..],
    )
    .unwrap();
    dir.write_tag(Tag::Compression, compression).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, photometric)
        .unwrap();
    dir.write_tag(Tag::StripOffsets, &offsets[..]).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, samples_per_pixel)
        .unwrap();
    dir.write_tag(Tag::RowsPerStrip, height).unwrap();
    dir.write_tag(Tag::StripByteCounts, &counts[..]).unwrap();
    dir.write_tag(Tag::PlanarConfiguration, if planar { 2u16 } else { 1u16 })
        .unwrap();
    if !extra_samples.is_empty() {
        dir.write_tag(Tag::ExtraSamples, extra_samples).unwrap();
    }
    dir.finish().unwrap();
    bytes.into_inner()
}

#[test]
fn reads_rgba_tiff_pages_composited_over_white_for_associated_and_unassociated_alpha() {
    // Associated alpha (ExtraSamples=1): premultiplied [0, 64, 128, 128] -> [127, 191, 255]
    let associated =
        encode_rgba_tiff_with_tags(2, 1, Some(&[1]), 1, &[200, 10, 20, 255, 0, 64, 128, 128]);
    let pages = read_tiff_pdf_pages_from_bytes(&associated, 1_000_000, None, 10).unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].color_space, "DeviceRGB");
    let ImagePayload::RawFlate {
        data,
        decode_params,
    } = &pages[0].payload
    else {
        panic!("expected RawFlate payload for RGBA TIFF");
    };
    assert!(decode_params.contains("/Colors 3"));
    assert_eq!(
        inflate_up_filtered(data, 2, 1, 3),
        vec![200, 10, 20, 127, 191, 255]
    );

    // Unassociated alpha (ExtraSamples=2): straight [0, 128, 255, 128] -> [127, 191, 255]
    let unassociated =
        encode_rgba_tiff_with_tags(2, 1, Some(&[2]), 1, &[200, 10, 20, 255, 0, 128, 255, 128]);
    let pages = read_tiff_pdf_pages_from_bytes(&unassociated, 1_000_000, None, 10).unwrap();
    let ImagePayload::RawFlate { data, .. } = &pages[0].payload else {
        panic!("expected RawFlate payload");
    };
    assert_eq!(
        inflate_up_filtered(data, 2, 1, 3),
        vec![200, 10, 20, 127, 191, 255]
    );

    // Omitted ExtraSamples (such as tiff::encoder::colortype::RGBA8) treats alpha as unassociated.
    let encoded = encode_rgba_tiff_with_tags(2, 1, None, 1, &[200, 10, 20, 255, 0, 128, 255, 128]);
    let pages = read_tiff_pdf_pages_from_bytes(&encoded, 1_000_000, None, 10).unwrap();
    let ImagePayload::RawFlate { data, .. } = &pages[0].payload else {
        panic!("expected RawFlate payload");
    };
    assert_eq!(
        inflate_up_filtered(data, 2, 1, 3),
        vec![200, 10, 20, 127, 191, 255]
    );

    // Neutral grayscale RGBA pages (like monochrome PDFs exported from canvas) emit compact DeviceGray.
    let neutral_rgba =
        encode_rgba_tiff_with_tags(2, 1, Some(&[1]), 6, &[40, 40, 40, 255, 0, 0, 0, 0]);
    let pages = read_tiff_pdf_pages_from_bytes(&neutral_rgba, 1_000_000, None, 10).unwrap();
    assert_eq!((pages[0].width, pages[0].height), (1, 2));
    assert_eq!(pages[0].color_space, "DeviceGray");
    let ImagePayload::RawFlate {
        data,
        decode_params,
    } = &pages[0].payload
    else {
        panic!("expected RawFlate payload");
    };
    assert!(decode_params.contains("/Colors 1"));
    assert_eq!(inflate_up_filtered(data, 1, 2, 1), vec![40, 255]);
}

#[test]
fn reads_gray_alpha_planar_and_unspecified_extra_sample_tiffs() {
    // 2-sample BlackIsZero + ExtraSamples=2 (unassociated alpha), ExtraSamples=1, and omitted ExtraSamples.
    for (extra, pixels, expected) in [
        (&[2u16][..], &[100u8, 255, 0, 128][..], vec![100u8, 127]),
        (&[1u16][..], &[100u8, 255, 64, 128][..], vec![100u8, 191]),
        (&[][..], &[100u8, 255, 0, 128][..], vec![100u8, 127]),
    ] {
        let tiff = encode_directory_tiff(2, 1, 1, 1, 2, extra, false, &[pixels]);
        let pages = read_tiff_pdf_pages_from_bytes(&tiff, 1_000_000, None, 10).unwrap();
        assert_eq!(pages[0].color_space, "DeviceGray");
        let ImagePayload::RawFlate { data, .. } = &pages[0].payload else {
            panic!("expected RawFlate payload");
        };
        assert_eq!(inflate_up_filtered(data, 2, 1, 1), expected);
    }

    // Standard planar RGBA (PlanarConfiguration=2, 4 separate planes) composites over white.
    let planar_rgba = encode_directory_tiff(
        2,
        1,
        1,
        2,
        4,
        &[2],
        true,
        &[&[200, 0], &[10, 128], &[20, 255], &[255, 128]],
    );
    let pages = read_tiff_pdf_pages_from_bytes(&planar_rgba, 1_000_000, None, 10).unwrap();
    let ImagePayload::RawFlate { data, .. } = &pages[0].payload else {
        panic!("expected RawFlate payload for planar RGBA");
    };
    assert_eq!(
        inflate_up_filtered(data, 2, 1, 3),
        vec![200, 10, 20, 127, 191, 255]
    );

    // Planar GrayA (PlanarConfiguration=2, 2 separate planes) composites over white.
    let planar_graya = encode_directory_tiff(2, 1, 1, 1, 2, &[2], true, &[&[100, 0], &[255, 128]]);
    let pages = read_tiff_pdf_pages_from_bytes(&planar_graya, 1_000_000, None, 10).unwrap();
    let ImagePayload::RawFlate { data, .. } = &pages[0].payload else {
        panic!("expected RawFlate payload for planar GrayA");
    };
    assert_eq!(inflate_up_filtered(data, 2, 1, 1), vec![100, 127]);

    // RGB with an unspecified auxiliary sample (ExtraSamples=0) keeps decoding as 3-channel RGB.
    let rgb_with_aux =
        encode_rgba_tiff_with_tags(2, 1, Some(&[0]), 1, &[10, 20, 30, 99, 40, 50, 60, 88]);
    let pages = read_tiff_pdf_pages_from_bytes(&rgb_with_aux, 1_000_000, None, 10).unwrap();
    assert_eq!(pages[0].color_space, "DeviceRGB");
    let ImagePayload::RawFlate { data, .. } = &pages[0].payload else {
        panic!("expected RawFlate payload for RGB+unspecified extra sample");
    };
    assert_eq!(
        inflate_up_filtered(data, 2, 1, 3),
        vec![10, 20, 30, 40, 50, 60]
    );
}

#[test]
fn decodes_single_strip_rgba_tiff_above_default_128_mib_strip_limit() {
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;

    // 600 DPI US Letter (5100 x 6600) single-strip RGBA = 134,640,000 raw bytes,
    // matching EVB Viewer's browser multi-page TIFF export and exceeding tiff's 128 MiB default.
    const WIDTH: u32 = 5_100;
    const HEIGHT: u32 = 6_600;
    let strip = vec![0xffu8; (WIDTH as usize) * (HEIGHT as usize) * 4];
    let mut tiff = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut tiff).unwrap();
        let mut image = encoder
            .new_image::<colortype::RGBA8>(WIDTH, HEIGHT)
            .unwrap();
        image.rows_per_strip(HEIGHT).unwrap();
        image
            .encoder()
            .write_tag(Tag::ExtraSamples, &[1u16][..])
            .unwrap();
        image.write_data(&strip).unwrap();
    }
    let pages =
        read_tiff_pdf_pages_from_bytes(tiff.get_ref(), crate::DEFAULT_MAX_IMAGE_PIXELS, None, 10)
            .unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!((pages[0].width, pages[0].height), (WIDTH, HEIGHT));
    assert_eq!(pages[0].color_space, "DeviceGray");
    drop(tiff);

    // Same frame stored in a single Deflate stored-block strip (StripByteCounts > raw_bytes).
    let mut zlib = ZlibEncoder::new(
        Vec::with_capacity(strip.len() + 16_384),
        Compression::none(),
    );
    zlib.write_all(&strip).unwrap();
    let deflated_strip = zlib.finish().unwrap();
    assert!(deflated_strip.len() > strip.len());
    drop(strip);
    let deflated_tiff =
        encode_directory_tiff(WIDTH, HEIGHT, 8, 2, 4, &[1], false, &[&deflated_strip]);
    drop(deflated_strip);
    let pages =
        read_tiff_pdf_pages_from_bytes(&deflated_tiff, crate::DEFAULT_MAX_IMAGE_PIXELS, None, 10)
            .unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!((pages[0].width, pages[0].height), (WIDTH, HEIGHT));
    assert_eq!(pages[0].color_space, "DeviceGray");
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn incompressible_rgba8_tiff_reservation_covers_retained_buffer_and_flate_peak() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 256;
    let pixels_count = (WIDTH as usize) * (HEIGHT as usize);
    let mut state = 0x2468_ace1u32;
    let mut pixels = Vec::with_capacity(pixels_count * 4);
    for _ in 0..pixels_count {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        pixels.push((state & 0xff) as u8);
        pixels.push(((state >> 8) & 0xff) as u8);
        pixels.push(((state >> 16) & 0xff) as u8);
        pixels.push(255);
    }

    let mut tiff_bytes = Vec::new();
    {
        let mut encoder = TiffEncoder::new(Cursor::new(&mut tiff_bytes)).unwrap();
        encoder
            .write_image::<colortype::RGBA8>(WIDTH, HEIGHT, &pixels)
            .unwrap();
    }

    let budget = crate::PipelineBudget::new(4, 16 * 1024 * 1024);
    let mut reservation = budget.empty_reservation(0);
    let mut actual_stream_capacity = 0u64;
    let pages = visit_tiff_pdf_pages_from_bytes_budgeted(
        &tiff_bytes,
        crate::DEFAULT_MAX_IMAGE_PIXELS,
        None,
        16,
        Some(TiffBudget::Page(&mut reservation)),
        |page| {
            actual_stream_capacity = page.payload_bytes();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(pages, 1);

    let decoded_rgba_bytes = (pixels_count * 4) as u64;
    let filter_row_bytes = u64::from(WIDTH) * 3 + 1;
    let actual_peak = decoded_rgba_bytes + filter_row_bytes + actual_stream_capacity;
    assert!(
        budget.metrics().peak_in_flight_bytes >= actual_peak,
        "RGBA8 peak reservation {} < actual peak {actual_peak}",
        budget.metrics().peak_in_flight_bytes
    );
    assert!(
        reservation.held_bytes() >= actual_stream_capacity,
        "RGBA8 retained reservation {} < actual stream capacity {actual_stream_capacity}",
        reservation.held_bytes()
    );
    let probed =
        probe_tiff_pdf_peak_bytes_from_bytes(&tiff_bytes, crate::DEFAULT_MAX_IMAGE_PIXELS, 16);
    assert_eq!(probed, budget.metrics().peak_in_flight_bytes);
}

#[test]
fn orient_tiff_pixels_and_bilevel_match_scalar_oracle_across_all_orientations() {
    let mut state = 0x517c_c1b7_2722_0a95u64;
    let mut next_byte = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 24) as u8
    };

    for &(w, h) in &[(1u32, 1u32), (7, 9), (13, 17), (33, 41), (73, 65)] {
        for channels in [1usize, 3] {
            let src: Vec<u8> = (0..(w as usize * h as usize * channels))
                .map(|_| next_byte())
                .collect();
            for orientation in 1u16..=8 {
                let (ow, oh, actual) =
                    orient_tiff_pixels(src.clone(), w, h, channels, orientation).unwrap();
                let (exp_w, exp_h) = if swaps_tiff_axes(orientation) {
                    (h, w)
                } else {
                    (w, h)
                };
                assert_eq!((ow, oh), (exp_w, exp_h));
                let mut expected = vec![0u8; ow as usize * oh as usize * channels];
                for y in 0..oh as usize {
                    for x in 0..ow as usize {
                        let (sx, sy) =
                            tiff_orientation_source(orientation, x, y, w as usize, h as usize);
                        let s_off = (sy * w as usize + sx) * channels;
                        let d_off = (y * ow as usize + x) * channels;
                        expected[d_off..d_off + channels]
                            .copy_from_slice(&src[s_off..s_off + channels]);
                    }
                }
                assert_eq!(
                    actual, expected,
                    "pixel orient mismatch w={w} h={h} ch={channels} o={orientation}"
                );
            }
        }

        // Bilevel orientation with deliberately dirty padding bits in the source.
        let stride = (w as usize).div_ceil(8);
        let src_bitmap: Vec<u8> = (0..(stride * h as usize)).map(|_| next_byte()).collect();
        let src_img = PbmP4Image {
            width: w,
            height: h,
            row_stride: stride,
            bitmap: src_bitmap.clone(),
        };
        for orientation in 2u16..=8 {
            let actual = orient_tiff_bilevel(src_img.clone(), orientation).unwrap();
            let (exp_w, exp_h) = if swaps_tiff_axes(orientation) {
                (h, w)
            } else {
                (w, h)
            };
            let exp_stride = (exp_w as usize).div_ceil(8);
            let mut expected = vec![0u8; exp_stride * exp_h as usize];
            for y in 0..exp_h as usize {
                for x in 0..exp_w as usize {
                    let (sx, sy) =
                        tiff_orientation_source(orientation, x, y, w as usize, h as usize);
                    if src_bitmap[sy * stride + sx / 8] & (0x80 >> (sx % 8)) != 0 {
                        expected[y * exp_stride + x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
            assert_eq!((actual.width, actual.height), (exp_w, exp_h));
            assert_eq!(actual.row_stride, exp_stride);
            assert_eq!(
                actual.bitmap, expected,
                "bilevel orient mismatch w={w} h={h} o={orientation}"
            );
        }
    }
}

#[test]
fn tiff_alpha_compositing_matches_scalar_formula_exhaustively() {
    let pixel_count = 67usize;
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    let mut ga = Vec::with_capacity(pixel_count * 2);
    for i in 0..pixel_count {
        let r = ((i * 37) & 0xFF) as u8;
        let g = ((i * 73 + 11) & 0xFF) as u8;
        let b = ((i * 113 + 29) & 0xFF) as u8;
        let a = match i % 5 {
            0 => 0,
            1 => 255,
            2 => 128,
            3 => 1,
            _ => ((i * 53) & 0xFF) as u8,
        };
        rgba.extend_from_slice(&[r, g, b, a]);
        ga.extend_from_slice(&[r, a]);
    }
    let scalar = |s: u8, a: u8, assoc: bool| -> u8 {
        if a == 255 {
            s
        } else if assoc {
            s.saturating_add(255 - a)
        } else {
            composite_channel_over_white(s, a)
        }
    };
    for assoc in [false, true] {
        let actual_rgba = composite_rgba_onto_white_in_place(rgba.clone(), assoc);
        let expected_rgba: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|p| {
                [
                    scalar(p[0], p[3], assoc),
                    scalar(p[1], p[3], assoc),
                    scalar(p[2], p[3], assoc),
                ]
            })
            .collect();
        assert_eq!(actual_rgba, expected_rgba, "rgba assoc={assoc}");

        let actual_ga = composite_gray_alpha_onto_white_in_place(ga.clone(), assoc);
        let expected_ga: Vec<u8> = ga
            .chunks_exact(2)
            .map(|p| scalar(p[0], p[1], assoc))
            .collect();
        assert_eq!(actual_ga, expected_ga, "ga assoc={assoc}");

        // Planar RGBA8 with padded row stride.
        let (w, h, rs) = (21usize, 3usize, 24usize);
        let ps = rs * h;
        let mut planar = vec![0u8; ps * 4];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) % pixel_count;
                planar[y * rs + x] = rgba[idx * 4];
                planar[ps + y * rs + x] = rgba[idx * 4 + 1];
                planar[ps * 2 + y * rs + x] = rgba[idx * 4 + 2];
                planar[ps * 3 + y * rs + x] = rgba[idx * 4 + 3];
            }
        }
        let actual_planar = composite_planar_tiff_pixels(
            planar.clone(),
            w,
            h,
            TiffColorType::RGBA(8),
            assoc,
            4,
            ps,
            rs,
        )
        .unwrap();
        let mut expected_planar = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let a = planar[ps * 3 + y * rs + x];
                expected_planar.push(scalar(planar[y * rs + x], a, assoc));
                expected_planar.push(scalar(planar[ps + y * rs + x], a, assoc));
                expected_planar.push(scalar(planar[ps * 2 + y * rs + x], a, assoc));
            }
        }
        assert_eq!(actual_planar, expected_planar, "planar rgba assoc={assoc}");
    }
}

#[test]
fn a_1_bit_frame_may_be_eight_times_the_gray_limit() {
    let mut gray = Cursor::new(Vec::new());
    TiffEncoder::new(&mut gray)
        .unwrap()
        .new_image::<colortype::Gray8>(16, 16)
        .unwrap()
        .write_data(&[0; 256])
        .unwrap();
    let gray = gray.into_inner();
    let visit = |bytes: &[u8]| visit_tiff_pdf_pages_from_bytes(bytes, 32, None, 1, |_| Ok(()));
    assert!(visit(&gray).is_err());

    // Classic TIFF, one uncompressed 16x16 1-bit strip right after the IFD.
    let tags: [(u16, u32); 6] = [
        (256, 16),
        (257, 16),
        (258, 1),
        (262, 1),
        (273, 86),
        (279, 32),
    ];
    let mut tiff = b"II*\0\x08\0\0\0".to_vec();
    tiff.extend_from_slice(&6u16.to_le_bytes());
    for (tag, value) in tags {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&value.to_le_bytes());
    }
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(&[0; 32]);
    assert_eq!(visit(&tiff).unwrap(), 1);
}

#[test]
fn reads_multipage_tiff_beyond_previous_250_frame_cap() {
    let mut bytes = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut bytes).unwrap();
        for frame in 0..260u32 {
            let image = encoder.new_image::<colortype::Gray8>(1, 1).unwrap();
            image.write_data(&[(frame & 0xff) as u8]).unwrap();
        }
    }
    let tiff_bytes = bytes.into_inner();
    let options = crate::PdfBuildOptions::default();
    assert!(options.max_tiff_frames >= 260);
    let mut count = 0usize;
    let visited = visit_tiff_pdf_pages_from_bytes(
        &tiff_bytes,
        1_000_000,
        None,
        options.max_tiff_frames,
        |_| {
            count += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(visited, 260);
    assert_eq!(count, 260);
}

#[test]
fn rejects_hostile_cyclic_tiff_ifd_chain_immediately() {
    // Classic little-endian TIFF with two minimal 0-entry IFDs:
    // header (bytes 0..8) -> IFD 0 at offset 8 -> IFD 1 at offset 14 -> IFD 0 at offset 8.
    let mut cyclic = Vec::new();
    cyclic.extend_from_slice(b"II");
    cyclic.extend_from_slice(&42u16.to_le_bytes());
    cyclic.extend_from_slice(&8u32.to_le_bytes());
    // IFD 0 at offset 8: 0 entries, next IFD = 14
    cyclic.extend_from_slice(&0u16.to_le_bytes());
    cyclic.extend_from_slice(&14u32.to_le_bytes());
    // IFD 1 at offset 14: 0 entries, next IFD = 8 (cycle)
    cyclic.extend_from_slice(&0u16.to_le_bytes());
    cyclic.extend_from_slice(&8u32.to_le_bytes());

    let err =
        visit_tiff_pdf_pages_from_bytes(&cyclic, 1_000_000, None, DEFAULT_MAX_TIFF_FRAMES, |_| {
            Ok(())
        })
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("cyclic IFD"),
        "expected cyclic IFD error, got: {err}"
    );
    #[cfg(not(target_family = "wasm"))]
    assert_eq!(
        probe_tiff_pdf_peak_bytes_from_bytes(&cyclic, 1_000_000, DEFAULT_MAX_TIFF_FRAMES),
        0
    );
}
fn streamed_deflate_fixture(
    width: u32,
    height: u32,
    rows: u32,
) -> (Vec<u8>, Vec<Vec<u8>>, Vec<u8>) {
    let pixels: Vec<u8> = (0..width * height)
        .map(|i| ((i * 13 + i / width) % 251) as u8)
        .collect();
    let mut stored = Vec::new();
    for strip in pixels.chunks((width * rows) as usize) {
        use std::io::Write as _;
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(strip).unwrap();
        stored.push(z.finish().unwrap());
    }
    let source = streamed_gray_fixture(width, height, rows, 8, 8, 1, &stored);
    (source, stored, pixels)
}
fn streamed_gray_fixture(
    width: u32,
    height: u32,
    rows: u32,
    bits: u16,
    compression: u16,
    photo: u16,
    stored: &[Vec<u8>],
) -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut output).unwrap();
    let mut dir = encoder.image_directory().unwrap();
    let mut offsets = Vec::new();
    let mut counts = Vec::new();
    for strip in stored {
        offsets.push(u32::try_from(dir.write_data(strip.as_slice()).unwrap()).unwrap());
        counts.push(strip.len() as u32);
    }
    dir.write_tag(Tag::ImageWidth, width).unwrap();
    dir.write_tag(Tag::ImageLength, height).unwrap();
    dir.write_tag(Tag::BitsPerSample, bits).unwrap();
    dir.write_tag(Tag::Compression, compression).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, photo)
        .unwrap();
    dir.write_tag(Tag::SamplesPerPixel, 1u16).unwrap();
    dir.write_tag(Tag::RowsPerStrip, rows).unwrap();
    dir.write_tag(Tag::StripOffsets, &offsets[..]).unwrap();
    dir.write_tag(Tag::StripByteCounts, &counts[..]).unwrap();
    dir.write_tag(Tag::PlanarConfiguration, 1u16).unwrap();
    dir.finish().unwrap();
    output.into_inner()
}
#[test]
fn streamed_tiff_admits_bounded_multistrip_and_emits_one_continuous_stream() {
    let (bytes, _, pixels) = streamed_deflate_fixture(131, 129, 64);
    let budget = 8 * 1024 * 1024;
    assert!(visit_tiff_pdf_pages_from_bytes(&bytes, 1000, None, 10, |_| Ok(())).is_err());
    let descriptors = probe_tiff_frames(
        Cursor::new(&bytes),
        "streamed",
        1000,
        10,
        budget,
        |_| {},
        || Ok(()),
    )
    .unwrap();
    assert_eq!(descriptors.len(), 1);
    assert!(descriptors[0].streamed);
    assert!(descriptors[0].estimated_peak_bytes <= budget);
    let mut decoder = Decoder::new(Cursor::new(&bytes)).unwrap();
    let mut spill = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spill, None, budget, || Ok(())).unwrap();
    assert_eq!(
        (page.width, page.height, page.bits_per_component),
        (131, 129, 8)
    );
    assert_eq!(page.data.offset, 0);
    assert_eq!(page.data.len, spill.get_ref().len() as u64);
    assert!(matches!(
        page.codec,
        crate::pdf::TiffStreamCodec::Flate {
            predictor: true,
            invert: false
        }
    ));
    assert_eq!(inflate_up_filtered(spill.get_ref(), 131, 129, 1), pixels);
    let actual_pdf = crate::pdf::write_pdf_to_writer(Vec::new(), None, None, |writer| {
        writer.add_streamed_tiff_page(&page, &mut spill, None, None, 0, || Ok(()))
    })
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&actual_pdf)
            .matches("/Subtype /Image")
            .count(),
        1
    );
}
#[test]
fn streamed_tiff_copies_only_single_whole_deflate_stream() {
    let (bytes, stored, _) = streamed_deflate_fixture(131, 129, 129);
    let mut decoder = Decoder::new(Cursor::new(&bytes)).unwrap();
    let mut spill = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spill, None, 8 * 1024 * 1024, || Ok(()))
            .unwrap();
    assert!(matches!(
        page.codec,
        crate::pdf::TiffStreamCodec::Flate {
            predictor: false,
            invert: false
        }
    ));
    assert_eq!(spill.into_inner(), stored[0]);
}
#[test]
fn streamed_tiff_rejects_damaged_second_strip_and_observes_cancel() {
    let (mut bytes, _, _) = streamed_deflate_fixture(131, 129, 64);
    let mut decoder = Decoder::new(Cursor::new(&bytes)).unwrap();
    let offsets = decoder.get_tag_u64_vec(Tag::StripOffsets).unwrap();
    let counts = decoder.get_tag_u64_vec(Tag::StripByteCounts).unwrap();
    let mut calls = 0;
    let result = decode_streamed_tiff_frame(
        &mut decoder,
        &mut Cursor::new(Vec::new()),
        None,
        8 * 1024 * 1024,
        || {
            calls += 1;
            if calls == 2 {
                Err("stop streamed TIFF".into())
            } else {
                Ok(())
            }
        },
    );
    assert!(result.is_err());
    assert_eq!(calls, 2);
    drop(decoder);
    let start = offsets[1] as usize;
    bytes[start..start + counts[1] as usize].fill(0xff);
    let mut decoder = Decoder::new(Cursor::new(&bytes)).unwrap();
    assert!(decode_streamed_tiff_frame(
        &mut decoder,
        &mut Cursor::new(Vec::new()),
        None,
        8 * 1024 * 1024,
        || Ok(())
    )
    .is_err());
}
#[test]
fn streamed_tiff_multistrip_g4_uses_bounded_distributed_codec_choice() {
    let (w, h, rows) = (1025u32, 520u32, 64u32);
    let stride = (w as usize).div_ceil(8);
    for pattern in 0..3 {
        let mut canonical = vec![0u8; stride * h as usize];
        // Top and bottom strips blank. The second control has a blank late
        // interior sample, so earlier strong samples alone cannot bypass trial.
        if pattern != 0 {
            let end = if pattern == 1 { h - rows } else { 6 * rows };
            for y in rows as usize..end as usize {
                for x in 0..w as usize {
                    if (x / 2 + y / 32) % 2 != 0 {
                        canonical[y * stride + x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
        }
        let stored: Vec<_> = canonical
            .chunks(stride * rows as usize)
            .map(|strip| {
                evb_image_codecs::bilevel::encode_ccitt_g4_unverified(
                    strip,
                    w,
                    (strip.len() / stride) as u32,
                )
                .unwrap()
            })
            .collect();
        let tiff = streamed_gray_fixture(w, h, rows, 1, 4, 0, &stored);
        let budget = 32 * 1024 * 1024;
        let mut decoder = Decoder::new(Cursor::new(&tiff)).unwrap();
        let plan = tiff_stream_plan(&mut decoder, budget, || Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(plan.compare_bilevel, pattern != 1);
        let mut spool = Cursor::new(Vec::new());
        let page = decode_streamed_tiff_frame(
            &mut decoder,
            &mut spool,
            None,
            plan.estimated_peak_bytes,
            || Ok(()),
        )
        .unwrap();
        assert_eq!(page.bits_per_component, 1);
        if pattern == 1 {
            assert!(matches!(
                page.codec,
                crate::pdf::TiffStreamCodec::Flate {
                    predictor: false,
                    invert: false
                }
            ));
        }
        let bytes = &spool.get_ref()
            [page.data.offset as usize..(page.data.offset + page.data.len) as usize];
        match page.codec {
            crate::pdf::TiffStreamCodec::Flate {
                predictor: false,
                invert,
            } => {
                let mut readback = Vec::new();
                flate2::read::ZlibDecoder::new(bytes)
                    .read_to_end(&mut readback)
                    .unwrap();
                if !invert {
                    readback.iter_mut().for_each(|x| *x = !*x);
                }
                assert_eq!(readback, canonical);
            }
            crate::pdf::TiffStreamCodec::CcittG4 => {
                let mut readback = vec![0; canonical.len()];
                decode_g4_rows_slice(bytes, w, stride, &mut readback).unwrap();
                assert_eq!(readback, canonical);
            }
            crate::pdf::TiffStreamCodec::Jbig2 => {
                let readback = jbig2_codec::decode_pdf_generic_source(
                    bytes,
                    jbig2_codec::DecodeLimits::new(u64::from(w) * u64::from(h)),
                )
                .unwrap();
                assert_eq!(readback.rows, canonical);
            }
            _ => panic!("unexpected bilevel TIFF codec"),
        }
        let pdf = crate::pdf::write_pdf_to_writer(Vec::new(), None, None, |writer| {
            writer.add_streamed_tiff_page(&page, &mut spool, None, None, 0, || Ok(()))
        })
        .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&pdf)
                .matches("/Subtype /Image")
                .count(),
            1
        );
    }
}

#[test]
fn streamed_tiff_bilevel_multistrip_uses_one_g4_with_exact_pixels() {
    let (w, h, rows) = (133u32, 129u32, 64u32);
    let stride = (w as usize).div_ceil(8);
    let mut canonical = vec![0u8; stride * h as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            if (x / 13 + y / 11) % 2 == 0 {
                canonical[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    let stored: Vec<_> = canonical
        .chunks(stride * rows as usize)
        .map(|strip| {
            evb_image_codecs::bilevel::encode_ccitt_g4_unverified(
                strip,
                w,
                (strip.len() / stride) as u32,
            )
            .unwrap()
        })
        .collect();
    let tiff = streamed_gray_fixture(w, h, rows, 1, 4, 0, &stored);
    let mut decoder = Decoder::new(Cursor::new(&tiff)).unwrap();
    let mut spill = Cursor::new(Vec::new());
    let page = decode_streamed_tiff_frame(
        &mut decoder,
        &mut spill,
        None,
        2 * 1024 * 1024 + 64 * 1024,
        || Ok(()),
    )
    .unwrap();
    assert_eq!(
        (page.width, page.height, page.bits_per_component),
        (w, h, 1)
    );
    assert!(matches!(page.codec, crate::pdf::TiffStreamCodec::CcittG4));
    assert_eq!(
        spill.get_ref(),
        &evb_image_codecs::bilevel::encode_ccitt_g4_unverified(&canonical, w, h).unwrap()
    );
    let mut decoded = vec![0; canonical.len()];
    decode_g4_rows_slice(spill.get_ref(), w, stride, &mut decoded).unwrap();
    assert_eq!(decoded, canonical);
    let budget = 8 * 1024 * 1024;
    let frames = probe_tiff_frames(
        Cursor::new(&tiff),
        "bilevel candidates",
        1000,
        1,
        budget,
        |_| {},
        || Ok(()),
    )
    .unwrap();
    assert!(frames[0].streamed);
    let mut decoder = Decoder::new(Cursor::new(&tiff)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    // Worker must use the same weight admitted by the probe, not global budget.
    let page = decode_streamed_tiff_frame(
        &mut decoder,
        &mut spool,
        None,
        frames[0].estimated_peak_bytes,
        || Ok(()),
    )
    .unwrap();
    let flate = crate::flate::deflate_best_bytes(&canonical).unwrap();
    let g4 = evb_image_codecs::bilevel::encode_ccitt_g4_unverified(&canonical, w, h).unwrap();
    let jb = jbig2_codec::encode_pdf_generic_verified(jbig2_codec::Bilevel {
        width: w,
        height: h,
        rows: &canonical,
    })
    .unwrap();
    let expected = [flate.len(), g4.len(), jb.len()].into_iter().min().unwrap();
    assert_eq!(page.data.len, expected as u64);
    let bytes =
        &spool.get_ref()[page.data.offset as usize..(page.data.offset + page.data.len) as usize];
    match page.codec {
        crate::pdf::TiffStreamCodec::Flate {
            predictor: false,
            invert: true,
        } => {
            let mut readback = Vec::new();
            flate2::read::ZlibDecoder::new(bytes)
                .read_to_end(&mut readback)
                .unwrap();
            assert_eq!(readback, canonical);
        }
        crate::pdf::TiffStreamCodec::CcittG4 => {
            let mut readback = vec![0; canonical.len()];
            decode_g4_rows_slice(bytes, w, stride, &mut readback).unwrap();
            assert_eq!(readback, canonical);
        }
        crate::pdf::TiffStreamCodec::Jbig2 => {
            let readback = jbig2_codec::decode_pdf_generic_source(
                bytes,
                jbig2_codec::DecodeLimits::new(u64::from(w) * u64::from(h)),
            )
            .unwrap();
            assert_eq!(readback.rows, canonical);
        }
        _ => panic!("unexpected bilevel TIFF codec"),
    }
    let pdf = crate::pdf::write_pdf_to_writer(Vec::new(), None, None, |writer| {
        writer.add_streamed_tiff_page(&page, &mut spool, None, None, 0, || Ok(()))
    })
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&pdf)
            .matches("/Subtype /Image")
            .count(),
        1
    );
}
#[test]
fn streamed_packbits_giant_single_strip_is_admitted_without_full_bitmap() {
    // 512 MP, packed 64,000,000 bytes, but only a 1,600-byte active row.
    let (w, h) = (12_800u32, 40_000u32);
    let mut runs = Vec::with_capacity((w as usize / 8 * h as usize) / 32);
    for _ in 0..(w as usize / 8 * h as usize) / 64 {
        runs.extend_from_slice(&[193, 0xee]);
    }
    let input = streamed_gray_fixture(w, h, h, 1, 32773, 1, &[runs]);
    let budget = 16 * 1024 * 1024;
    let plan = probe_tiff_frames(
        Cursor::new(&input),
        "giant-packbits",
        1000,
        1,
        budget,
        |_| {},
        || Ok(()),
    )
    .unwrap();
    assert!(plan[0].streamed);
    assert!(plan[0].estimated_peak_bytes <= budget);
    // Do not hold the full page bitmap or run a huge test encode in every unit
    // run; small actual multi-strip G4 equality above proves the row encoder.
}
#[test]
fn streamed_tiff_preserves_rgb_and_16bit_and_exact_packed_gray() {
    for (bits, photo, channels, raw, expected) in [
        (2u16, 1u16, 1u16, vec![0x1b, 0xe4], vec![0x1b, 0xe4]),
        (4, 0, 1, vec![0x17, 0xb2], vec![0x17, 0xb2]),
        (
            16,
            1,
            1,
            vec![0x12, 0xab, 0x00, 0xff],
            vec![0xab, 0x12, 0xff, 0x00],
        ),
        (8, 2, 3, vec![1, 2, 3, 4, 5, 6], vec![1, 2, 3, 4, 5, 6]),
        (
            8,
            5,
            4,
            vec![1, 2, 3, 4, 5, 6, 7, 8],
            vec![1, 2, 3, 4, 5, 6, 7, 8],
        ),
    ] {
        use std::io::Write as _;
        let width = if bits < 8 { 8 / u32::from(bits) * 2 } else { 2 };
        let mut compressor =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        compressor.write_all(&raw).unwrap();
        let z = compressor.finish().unwrap();
        let mut out = Cursor::new(Vec::new());
        let mut encoder = TiffEncoder::new(&mut out).unwrap();
        let mut dir = encoder.image_directory().unwrap();
        let offset = u32::try_from(dir.write_data(z.as_slice()).unwrap()).unwrap();
        dir.write_tag(Tag::ImageWidth, width).unwrap();
        dir.write_tag(Tag::ImageLength, 1u32).unwrap();
        dir.write_tag(Tag::BitsPerSample, &vec![bits; channels as usize][..])
            .unwrap();
        dir.write_tag(Tag::Compression, 8u16).unwrap();
        dir.write_tag(Tag::PhotometricInterpretation, photo)
            .unwrap();
        dir.write_tag(Tag::SamplesPerPixel, channels).unwrap();
        dir.write_tag(Tag::RowsPerStrip, 1u32).unwrap();
        dir.write_tag(Tag::StripOffsets, offset).unwrap();
        dir.write_tag(Tag::StripByteCounts, z.len() as u32).unwrap();
        dir.finish().unwrap();
        let input = out.into_inner();
        assert_eq!(&input[..2], b"II", "fixture source sample byte order");
        let budget = 8 * 1024 * 1024;
        let frames = probe_tiff_frames(
            Cursor::new(&input),
            "color",
            1,
            1,
            budget,
            |_| {},
            || Ok(()),
        )
        .unwrap();
        assert!(
            frames[0].streamed,
            "legal color frame must not use old per-page pixel limit"
        );
        let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
        let mut spill = Cursor::new(Vec::new());
        let page =
            decode_streamed_tiff_frame(&mut decoder, &mut spill, None, budget, || Ok(())).unwrap();
        assert_eq!(page.bits_per_component, bits as u8);
        assert_eq!(
            matches!(page.color_space, crate::pdf::TiffColorSpace::Cmyk),
            photo == 5
        );
        let mut unpacked = Vec::new();
        flate2::read::ZlibDecoder::new(&spill.get_ref()[..])
            .read_to_end(&mut unpacked)
            .unwrap();
        if matches!(
            page.codec,
            crate::pdf::TiffStreamCodec::Flate {
                predictor: true,
                ..
            }
        ) {
            assert_eq!(&unpacked[1..], expected);
        } else {
            assert_eq!(unpacked, expected);
        }
        if photo == 0 {
            assert!(matches!(
                page.codec,
                crate::pdf::TiffStreamCodec::Flate { invert: true, .. }
            ));
        }
    }
}

#[test]
fn streamed_chunky_tile_band_has_exact_visible_edge_pixels() {
    let (width, height, tile) = (19u32, 17u32, 16u32);
    let mut out = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut out).unwrap();
    let mut dir = encoder.image_directory().unwrap();
    let mut offsets = Vec::new();
    let mut counts = Vec::new();
    for y in [0, tile] {
        for x in [0, tile] {
            use std::io::Write as _;
            let mut pixels = Vec::new();
            for j in 0..tile {
                for i in 0..tile {
                    let (px, py) = (x + i, y + j);
                    pixels.push(if px < width && py < height {
                        (px + py * width) as u8
                    } else {
                        255
                    });
                }
            }
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(&pixels).unwrap();
            let z = z.finish().unwrap();
            offsets.push(u32::try_from(dir.write_data(z.as_slice()).unwrap()).unwrap());
            counts.push(z.len() as u32);
        }
    }
    dir.write_tag(Tag::ImageWidth, width).unwrap();
    dir.write_tag(Tag::ImageLength, height).unwrap();
    dir.write_tag(Tag::BitsPerSample, 8u16).unwrap();
    dir.write_tag(Tag::Compression, 8u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, 1u16).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, 1u16).unwrap();
    dir.write_tag(Tag::TileWidth, tile).unwrap();
    dir.write_tag(Tag::TileLength, tile).unwrap();
    dir.write_tag(Tag::TileOffsets, &offsets[..]).unwrap();
    dir.write_tag(Tag::TileByteCounts, &counts[..]).unwrap();
    dir.finish().unwrap();
    let source = out.into_inner();
    let budget = 8 * 1024 * 1024;
    let frames = probe_tiff_frames(
        Cursor::new(&source),
        "tiles",
        1,
        1,
        budget,
        |_| {},
        || Ok(()),
    )
    .unwrap();
    assert!(frames[0].streamed);
    let mut decoder = Decoder::new(Cursor::new(source)).unwrap();
    let mut spill = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spill, None, budget, || Ok(())).unwrap();
    assert_eq!((page.width, page.height), (width, height));
    assert!(matches!(
        page.codec,
        crate::pdf::TiffStreamCodec::Flate {
            predictor: true,
            invert: false
        }
    ));
    assert_eq!(
        inflate_up_filtered(spill.get_ref(), width as usize, height as usize, 1),
        (0..width * height).map(|i| i as u8).collect::<Vec<_>>()
    );
}
#[test]
fn streamed_large_gray8_keeps_source_depth_without_bilevel_trial() {
    // Just above the small-buffer cutoff, with exactly representable samples.
    // A speed-first route must not traverse the full frame to seek a smaller depth.
    let (w, h, rows) = (257u32, 256u32, 64u32);
    let pixels: Vec<u8> = (0..w * h).map(|i| ((i % 4) * 85) as u8).collect();
    let mut stored = Vec::new();
    for strip in pixels.chunks((w * rows) as usize) {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut z, strip).unwrap();
        stored.push(z.finish().unwrap());
    }
    let input = streamed_gray_fixture(w, h, rows, 8, 8, 1, &stored);
    let budget = 8 * 1024 * 1024;
    let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
    let plan = tiff_stream_plan(&mut decoder, budget, || Ok(()))
        .unwrap()
        .unwrap();
    assert!(!plan.compare_bilevel);
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, budget, || Ok(())).unwrap();
    assert_eq!(page.bits_per_component, 8);
    assert_eq!(
        inflate_up_filtered(spool.get_ref(), w as usize, h as usize, 1),
        pixels
    );
}

#[test]
fn streamed_small_gray8_packs_odd_width_and_checks_last_sample() {
    for (pixels, expected_bits, expected_bytes) in [
        (
            vec![0, 85, 170, 255, 85, 255, 170, 85, 0, 170],
            2,
            vec![0x1b, 0x40, 0xe4, 0x80],
        ),
        (
            vec![0, 17, 34, 238, 255, 255, 238, 34, 17, 0],
            4,
            vec![0x01, 0x2e, 0xf0, 0xfe, 0x21, 0x00],
        ),
        (
            vec![0, 17, 34, 238, 255, 255, 238, 34, 17, 1],
            8,
            vec![0, 17, 34, 238, 255, 255, 238, 34, 17, 1],
        ),
    ] {
        let input = streamed_gray_fixture(
            5,
            2,
            1,
            8,
            1,
            1,
            &[pixels[..5].to_vec(), pixels[5..].to_vec()],
        );
        let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
        let mut spool = Cursor::new(Vec::new());
        let page =
            decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 8 * 1024 * 1024, || Ok(()))
                .unwrap();
        assert_eq!(page.bits_per_component, expected_bits);
        let stride = (5usize * usize::from(expected_bits)).div_ceil(8);
        assert_eq!(
            inflate_up_filtered(spool.get_ref(), stride, 2, 1),
            expected_bytes
        );
    }
}

#[test]
fn streamed_gray_reduces_only_exact_representable_samples() {
    let pixels = [0, 85, 170, 255, 255, 170, 85, 0];
    let input = streamed_gray_fixture(
        4,
        2,
        1,
        8,
        1,
        1,
        &[pixels[..4].to_vec(), pixels[4..].to_vec()],
    );
    let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 8 * 1024 * 1024, || Ok(()))
            .unwrap();
    assert_eq!(page.bits_per_component, 2);
    assert_eq!(
        inflate_up_filtered(spool.get_ref(), 1, 2, 1),
        vec![0x1b, 0xe4]
    );

    let input = streamed_gray_fixture(
        4,
        2,
        1,
        8,
        1,
        1,
        &[vec![0, 85, 170, 255], vec![255, 171, 85, 0]],
    );
    let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 8 * 1024 * 1024, || Ok(()))
            .unwrap();
    assert_eq!(page.bits_per_component, 8);
    assert_eq!(
        inflate_up_filtered(spool.get_ref(), 4, 2, 1),
        vec![0, 85, 170, 255, 255, 171, 85, 0]
    );

    let input = streamed_gray_fixture(
        4,
        2,
        1,
        8,
        1,
        1,
        &[vec![0, 255, 0, 255], vec![255, 0, 255, 0]],
    );
    let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page = decode_streamed_tiff_frame(
        &mut decoder,
        &mut spool,
        None,
        2 * 1024 * 1024 + 64 * 1024,
        || Ok(()),
    )
    .unwrap();
    assert_eq!(page.bits_per_component, 1);
    assert!(matches!(page.codec, crate::pdf::TiffStreamCodec::CcittG4));
    let mut decoded = vec![0; 2];
    decode_g4_rows_slice(spool.get_ref(), 4, 1, &mut decoded).unwrap();
    assert_eq!(decoded, vec![0xa0, 0x50]);
}
#[test]
fn streamed_planar_rgb_has_exact_channel_order() {
    let red = [10, 20, 30, 40, 50, 60];
    let green = [70, 80, 90, 100, 110, 120];
    let blue = [130, 140, 150, 160, 170, 180];
    let input = encode_directory_tiff(3, 2, 1, 2, 3, &[], true, &[&red, &green, &blue]);
    let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
    let mut spill = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spill, None, 8 * 1024 * 1024, || Ok(()))
            .unwrap();
    assert!(matches!(page.color_space, crate::pdf::TiffColorSpace::Rgb));
    assert_eq!(
        inflate_up_filtered(spill.get_ref(), 3, 2, 3),
        (0..red.len())
            .flat_map(|i| [red[i], green[i], blue[i]])
            .collect::<Vec<_>>()
    );
}

#[test]
fn streamed_rgba_keeps_color_and_opacity_samples_in_two_continuous_streams() {
    for associated in [false, true] {
        let rgba = if associated {
            [
                0, 0, 0, 0, 20, 10, 30, 64, 50, 70, 100, 128, 120, 130, 140, 255,
            ]
        } else {
            [
                200, 180, 160, 0, 80, 40, 120, 64, 100, 140, 200, 128, 120, 130, 140, 255,
            ]
        };
        let input = encode_directory_tiff(
            2,
            2,
            1,
            2,
            4,
            &[if associated { 1 } else { 2 }],
            false,
            &[&rgba],
        );
        let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
        let mut spill = Cursor::new(Vec::new());
        let page =
            decode_streamed_tiff_frame(&mut decoder, &mut spill, None, 8 * 1024 * 1024, || Ok(()))
                .unwrap();
        assert!(matches!(page.color_space, crate::pdf::TiffColorSpace::Rgb));
        let alpha = page.alpha.as_ref().unwrap();
        assert_eq!(alpha.associated, associated);
        let raw = spill.get_ref();
        let main = &raw[page.data.offset as usize..(page.data.offset + page.data.len) as usize];
        let mask = &raw[alpha.data.offset as usize..(alpha.data.offset + alpha.data.len) as usize];
        assert_eq!(
            inflate_up_filtered(main, 2, 2, 3),
            rgba.chunks_exact(4)
                .flat_map(|p| p[..3].iter().copied())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            inflate_up_filtered(mask, 2, 2, 1),
            rgba.chunks_exact(4).map(|p| p[3]).collect::<Vec<_>>()
        );
    }
}
#[test]
fn streamed_orientation_is_physical_for_every_tiff_orientation() {
    let (w, h) = (5u32, 3u32);
    let pixels = (0..w * h).map(|n| (n * 13 + 1) as u8).collect::<Vec<_>>();
    for orientation in 1..=8 {
        let mut out = Cursor::new(Vec::new());
        let mut encoder = TiffEncoder::new(&mut out).unwrap();
        let mut dir = encoder.image_directory().unwrap();
        let off = u32::try_from(dir.write_data(pixels.as_slice()).unwrap()).unwrap();
        dir.write_tag(Tag::ImageWidth, w).unwrap();
        dir.write_tag(Tag::ImageLength, h).unwrap();
        dir.write_tag(Tag::BitsPerSample, 8u16).unwrap();
        dir.write_tag(Tag::Compression, 1u16).unwrap();
        dir.write_tag(Tag::PhotometricInterpretation, 1u16).unwrap();
        dir.write_tag(Tag::SamplesPerPixel, 1u16).unwrap();
        dir.write_tag(Tag::RowsPerStrip, h).unwrap();
        dir.write_tag(Tag::StripOffsets, off).unwrap();
        dir.write_tag(Tag::StripByteCounts, pixels.len() as u32)
            .unwrap();
        dir.write_tag(Tag::Orientation, orientation).unwrap();
        dir.finish().unwrap();
        let mut decoder = Decoder::new(Cursor::new(out.into_inner())).unwrap();
        let mut spool = Cursor::new(Vec::new());
        let page =
            decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 16 * 1024 * 1024, || Ok(()))
                .unwrap();
        let (ow, oh, expected) = orient_tiff_pixels(pixels.clone(), w, h, 1, orientation).unwrap();
        assert_eq!((page.width, page.height, page.orientation), (ow, oh, 1));
        let bytes = &spool.get_ref()
            [page.data.offset as usize..(page.data.offset + page.data.len) as usize];
        assert_eq!(
            inflate_up_filtered(bytes, ow as usize, oh as usize, 1),
            expected
        );
    }
}
#[test]
fn physical_orientation_spill_transposes_odd_packed_rows() {
    let (w, h, bits) = (9u32, 7u32, 1u8);
    let stride = (w as usize).div_ceil(8);
    let mut raw = vec![0u8; stride * h as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            if (x + 2 * y) % 3 == 0 {
                raw[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    for orientation in 2..=8 {
        let mut expected = Vec::new();
        let (ow, oh) = if swaps_tiff_axes(orientation) {
            (h, w)
        } else {
            (w, h)
        };
        for y in 0..oh as usize {
            let mut row = vec![0; (ow as usize).div_ceil(8)];
            for x in 0..ow as usize {
                let (sx, sy) = tiff_orientation_source(orientation, x, y, w as usize, h as usize);
                if raw[sy * stride + sx / 8] & (0x80 >> (sx % 8)) != 0 {
                    row[x / 8] |= 0x80 >> (x % 8);
                }
            }
            expected.extend_from_slice(&row);
        }
        let mut source = Cursor::new(raw.clone());
        let shared = std::cell::RefCell::new(&mut source);
        let mut actual = Vec::new();
        emit_physical_tiff_rows(
            &shared,
            0,
            (w, h),
            (bits, 1),
            orientation,
            4,
            || Ok(()),
            |row| {
                actual.extend_from_slice(row);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(actual, expected, "orientation {orientation}");
    }
}
#[test]
fn rotated_streamed_alpha_keeps_exact_associated_and_unassociated_samples() {
    for associated in [false, true] {
        let rgba = if associated {
            vec![
                0, 0, 0, 0, 20, 10, 30, 64, 50, 70, 100, 128, 120, 130, 140, 255, 5, 6, 7, 32, 50,
                20, 10, 80,
            ]
        } else {
            vec![
                200, 180, 160, 0, 80, 40, 120, 64, 100, 140, 200, 128, 120, 130, 140, 255, 50, 60,
                70, 32, 100, 40, 20, 80,
            ]
        };
        let mut out = Cursor::new(Vec::new());
        let mut encoder = TiffEncoder::new(&mut out).unwrap();
        let mut dir = encoder.image_directory().unwrap();
        let off = u32::try_from(dir.write_data(rgba.as_slice()).unwrap()).unwrap();
        dir.write_tag(Tag::ImageWidth, 2u32).unwrap();
        dir.write_tag(Tag::ImageLength, 3u32).unwrap();
        dir.write_tag(Tag::BitsPerSample, &[8u16, 8, 8, 8][..])
            .unwrap();
        dir.write_tag(Tag::Compression, 1u16).unwrap();
        dir.write_tag(Tag::PhotometricInterpretation, 2u16).unwrap();
        dir.write_tag(Tag::SamplesPerPixel, 4u16).unwrap();
        dir.write_tag(Tag::RowsPerStrip, 3u32).unwrap();
        dir.write_tag(Tag::StripOffsets, off).unwrap();
        dir.write_tag(Tag::StripByteCounts, rgba.len() as u32)
            .unwrap();
        dir.write_tag(
            Tag::ExtraSamples,
            &[if associated { 1u16 } else { 2u16 }][..],
        )
        .unwrap();
        dir.write_tag(Tag::Orientation, 6u16).unwrap();
        dir.finish().unwrap();
        let mut decoder = Decoder::new(Cursor::new(out.into_inner())).unwrap();
        let mut spool = Cursor::new(Vec::new());
        let page =
            decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 16 * 1024 * 1024, || Ok(()))
                .unwrap();
        assert_eq!((page.width, page.height, page.orientation), (3, 2, 1));
        let expected = orient_tiff_pixels(rgba, 2, 3, 4, 6).unwrap().2;
        let alpha = page.alpha.as_ref().unwrap();
        assert_eq!(alpha.associated, associated);
        let raw = spool.get_ref();
        let extract = |range: &crate::pdf::StreamData| {
            &raw[range.offset as usize..(range.offset + range.len) as usize]
        };
        assert_eq!(
            inflate_up_filtered(extract(&page.data), 3, 2, 3),
            expected
                .chunks_exact(4)
                .flat_map(|p| p[..3].iter().copied())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            inflate_up_filtered(extract(&alpha.data), 3, 2, 1),
            expected.chunks_exact(4).map(|p| p[3]).collect::<Vec<_>>()
        );
    }
}

#[test]
fn streamed_tiff_preflight_reuses_local_ifd_read_block() {
    use std::cell::Cell;
    use std::io::{self, Read, Seek, SeekFrom};
    struct CountReads<'a>(Cursor<Vec<u8>>, &'a Cell<usize>);
    impl Read for CountReads<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.1.set(self.1.get() + 1);
            self.0.read(bytes)
        }
    }
    impl Seek for CountReads<'_> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.0.seek(pos)
        }
    }
    for count in [128usize, 1024] {
        let mut bytes = Vec::new();
        {
            let mut encoder = TiffEncoder::new(Cursor::new(&mut bytes)).unwrap();
            for _ in 0..count {
                encoder
                    .write_image::<colortype::Gray8>(4, 3, &[77; 12])
                    .unwrap();
            }
        }
        let blocks = bytes.len().div_ceil(64 * 1024);
        if count == 128 {
            assert_eq!(blocks, 1);
        } else {
            assert!(blocks > 1);
        }
        let reads = Cell::new(0);
        let frames = probe_tiff_frames(
            CountReads(Cursor::new(bytes), &reads),
            "book.tiff",
            1_000_000,
            count,
            64 * 1024 * 1024,
            |_| {},
            || Ok(()),
        )
        .unwrap();
        assert_eq!(frames.len(), count);
        assert!(
            reads.get() <= blocks * 4,
            "{count} local frames in {blocks} blocks required {} backing reads",
            reads.get()
        );
    }
}

#[test]
fn streamed_tiff_preflight_cancel_stops_before_next_ifd() {
    use std::cell::{Cell, RefCell};
    use std::io;
    let mut bytes = Vec::new();
    {
        let mut encoder = TiffEncoder::new(Cursor::new(&mut bytes)).unwrap();
        for _ in 0..4 {
            encoder
                .write_image::<colortype::Gray8>(4, 3, &[77; 12])
                .unwrap();
        }
    }
    let cancelled = Cell::new(false);
    let seen = RefCell::new(Vec::new());
    let error = probe_tiff_frames(
        Cursor::new(bytes),
        "book.tiff",
        1_000_000,
        100,
        64 * 1024 * 1024,
        |index| {
            seen.borrow_mut().push(index);
            if index == 1 {
                cancelled.set(true);
            }
        },
        || {
            if cancelled.get() {
                Err(io::Error::from(io::ErrorKind::Interrupted).into())
            } else {
                Ok(())
            }
        },
    )
    .err()
    .expect("preflight cancelled");
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::Interrupted
    );
    assert_eq!(*seen.borrow(), [0, 1]);
}

#[test]
fn streamed_tiff_preflight_cycle_names_the_repeated_ifd() {
    use std::cell::Cell;
    let mut bytes = Vec::new();
    TiffEncoder::new(Cursor::new(&mut bytes))
        .unwrap()
        .write_image::<colortype::Gray8>(4, 3, &[77; 12])
        .unwrap();
    assert_eq!(&bytes[..2], b"II");
    let first = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes(bytes[first..first + 2].try_into().unwrap()) as usize;
    let next = first + 2 + count * 12;
    bytes[next..next + 4].copy_from_slice(&(first as u32).to_le_bytes());
    let page = Cell::new(None);
    let error = probe_tiff_frames(
        Cursor::new(bytes),
        "cycle.tiff",
        1_000_000,
        100,
        64 * 1024 * 1024,
        |index| page.set(Some(index + 1)),
        || Ok(()),
    )
    .err()
    .expect("cyclic IFD rejected");
    assert!(error.to_string().contains("cyclic IFD chain"));
    assert_eq!(page.get(), Some(2));
}
#[test]
fn image_job_keeps_unspecified_rgb_auxiliary_sample_ignored() {
    use evb_native_support::job::Host;
    use std::io;
    struct AuxHost(Vec<u8>);
    impl Host for AuxHost {
        fn input_len(&self, i: usize) -> io::Result<u64> {
            if i == 0 {
                Ok(self.0.len() as u64)
            } else {
                Err(io::ErrorKind::NotFound.into())
            }
        }
        fn read_at(&self, i: usize, o: u64, b: &mut [u8]) -> io::Result<()> {
            if i != 0 {
                return Err(io::ErrorKind::NotFound.into());
            }
            let o = usize::try_from(o).map_err(io::Error::other)?;
            let src = self
                .0
                .get(o..o.checked_add(b.len()).ok_or(io::ErrorKind::UnexpectedEof)?)
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            b.copy_from_slice(src);
            Ok(())
        }
        fn create(&self, _: &str) -> io::Result<Box<dyn io::Write + '_>> {
            Ok(Box::new(io::sink()))
        }
        fn scratch(&self, _: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn rename(&self, _: &str, _: &str) -> io::Result<()> {
            Ok(())
        }
        fn remove(&self, _: &str) -> io::Result<()> {
            Ok(())
        }
        fn progress(&self, _: u32, _: u32) -> io::Result<()> {
            Ok(())
        }
        fn workers(&self) -> usize {
            1
        }
    }
    let source = encode_rgba_tiff_with_tags(2, 1, Some(&[0]), 1, &[10, 20, 30, 99, 40, 50, 60, 88]);
    let mut pdf = Vec::new();
    assert_eq!(
        crate::job::write_images(
            &AuxHost(source),
            &mut pdf,
            &["aux.tiff".to_owned()],
            0,
            1,
            None
        )
        .unwrap(),
        1
    );
    let start = pdf
        .windows(b"/Subtype /Image".len())
        .position(|w| w == b"/Subtype /Image")
        .unwrap();
    let dict = &pdf[start..];
    let stream = dict
        .windows(b"stream\n".len())
        .position(|w| w == b"stream\n")
        .unwrap();
    let text = std::str::from_utf8(&dict[..stream]).unwrap();
    assert!(text.contains("/ColorSpace /DeviceRGB"));
    let len = text
        .split("/Length ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let data = &dict[stream + 7..stream + 7 + len];
    assert_eq!(
        inflate_up_filtered(data, 2, 1, 3),
        vec![10, 20, 30, 40, 50, 60]
    );
}
#[test]
fn streamed_fractional_dpi_is_preserved_once_through_physical_orientation() {
    let mut out = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut out).unwrap();
    let mut image = encoder.new_image::<colortype::Gray8>(3, 2).unwrap();
    image.x_resolution(Rational { n: 1201, d: 4 });
    image.y_resolution(Rational { n: 299, d: 2 });
    image.resolution_unit(ResolutionUnit::Inch);
    image.encoder().write_tag(Tag::Orientation, 6u16).unwrap();
    image.write_data(&[1, 2, 3, 4, 5, 6]).unwrap();
    let input = out.into_inner();
    let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
    let mut spill = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spill, None, 16 * 1024 * 1024, || Ok(()))
            .unwrap();
    assert_eq!((page.width, page.height, page.orientation), (2, 3, 1));
    assert_eq!((page.dpi_x, page.dpi_y), (149.5, 300.25));
}
fn palette_stream_fixture(map: &[u16]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut out).unwrap();
    let mut dir = encoder.image_directory().unwrap();
    let off1 = u32::try_from(dir.write_data(&[0x1bu8][..]).unwrap()).unwrap();
    let off2 = u32::try_from(dir.write_data(&[0xe4u8][..]).unwrap()).unwrap();
    dir.write_tag(Tag::ImageWidth, 4u32).unwrap();
    dir.write_tag(Tag::ImageLength, 2u32).unwrap();
    dir.write_tag(Tag::BitsPerSample, 2u16).unwrap();
    dir.write_tag(Tag::Compression, 1u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, 3u16).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, 1u16).unwrap();
    dir.write_tag(Tag::RowsPerStrip, 1u32).unwrap();
    dir.write_tag(Tag::StripOffsets, &[off1, off2][..]).unwrap();
    dir.write_tag(Tag::StripByteCounts, &[1u32, 1][..]).unwrap();
    dir.write_tag(Tag::ColorMap, map).unwrap();
    dir.finish().unwrap();
    out.into_inner()
}

#[test]
fn streamed_palette_preserves_exact_indices_or_full_16bit_color_values() {
    let mut map = [0u16, 65535, 0, 65535, 0, 0, 65535, 65535, 0, 0, 0, 65535];
    let budget = 8 * 1024 * 1024;
    let source = palette_stream_fixture(&map);
    let desc = probe_tiff_frames(
        Cursor::new(&source),
        "palette",
        1,
        1,
        budget,
        |_| {},
        || Ok(()),
    )
    .unwrap();
    assert!(desc[0].streamed);
    let mut decoder = Decoder::new(Cursor::new(source)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, budget, || Ok(())).unwrap();
    let crate::pdf::TiffColorSpace::Indexed(lut) = page.color_space else {
        panic!("expected exact Indexed lookup");
    };
    assert_eq!(lut, vec![0, 0, 0, 255, 0, 0, 0, 255, 0, 255, 255, 255]);
    assert_eq!(page.bits_per_component, 2);
    let mut decoded = Vec::new();
    flate2::read::ZlibDecoder::new(&spool.get_ref()[..])
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, vec![0x1b, 0xe4]);

    map[1] = 0x1234; // cannot be represented by any exact 8-bit LUT entry
    let mut decoder = Decoder::new(Cursor::new(palette_stream_fixture(&map))).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, budget, || Ok(())).unwrap();
    assert!(matches!(page.color_space, crate::pdf::TiffColorSpace::Rgb));
    assert_eq!(page.bits_per_component, 16);
    let expected = [0usize, 1, 2, 3, 3, 2, 1, 0]
        .into_iter()
        .flat_map(|i| [map[i], map[4 + i], map[8 + i]])
        .flat_map(u16::to_be_bytes)
        .collect::<Vec<_>>();
    assert_eq!(inflate_up_filtered(spool.get_ref(), 8, 2, 3), expected);
}
fn jpeg_tiff_fixture(
    width: u32,
    height: u32,
    rows: u32,
    stored: &[Vec<u8>],
    tables: Option<&[u8]>,
) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut out).unwrap();
    let mut dir = encoder.image_directory().unwrap();
    let mut offsets = Vec::new();
    let mut counts = Vec::new();
    for strip in stored {
        offsets.push(u32::try_from(dir.write_data(strip.as_slice()).unwrap()).unwrap());
        counts.push(strip.len() as u32);
    }
    dir.write_tag(Tag::ImageWidth, width).unwrap();
    dir.write_tag(Tag::ImageLength, height).unwrap();
    dir.write_tag(Tag::BitsPerSample, 8u16).unwrap();
    dir.write_tag(Tag::Compression, 7u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, 1u16).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, 1u16).unwrap();
    dir.write_tag(Tag::RowsPerStrip, rows).unwrap();
    dir.write_tag(Tag::StripOffsets, &offsets[..]).unwrap();
    dir.write_tag(Tag::StripByteCounts, &counts[..]).unwrap();
    if let Some(tables) = tables {
        dir.write_tag(Tag::JPEGTables, tables).unwrap();
    }
    dir.finish().unwrap();
    out.into_inner()
}
fn small_gray_jpeg(w: u16, h: u16, pixels: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    jpeg_encoder::Encoder::new(&mut bytes, 95)
        .encode(pixels, w, h, jpeg_encoder::ColorType::Luma)
        .unwrap();
    bytes
}
fn independently_decode_gray_jpeg(bytes: &[u8]) -> Vec<u8> {
    let options = zune_jpeg::zune_core::options::DecoderOptions::default()
        .set_strict_mode(true)
        .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::Luma);
    zune_jpeg::JpegDecoder::new_with_options(Cursor::new(bytes), options)
        .decode()
        .unwrap()
}
#[test]
fn streamed_jpeg_tiff_copies_one_whole_scan_and_decodes_multistrip_losslessly() {
    let jpeg = small_gray_jpeg(8, 4, &(0..32).map(|v| (v * 7) as u8).collect::<Vec<_>>());
    let input = jpeg_tiff_fixture(8, 4, 4, std::slice::from_ref(&jpeg), None);
    let budget = 16 * 1024 * 1024;
    let desc =
        probe_tiff_frames(Cursor::new(&input), "jpeg", 1, 1, budget, |_| {}, || Ok(())).unwrap();
    assert!(desc[0].streamed);
    let mut decoder = Decoder::new(Cursor::new(input)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, budget, || Ok(())).unwrap();
    assert!(matches!(
        page.codec,
        crate::pdf::TiffStreamCodec::Jpeg {
            color_transform: None
        }
    ));
    assert_eq!(spool.into_inner(), jpeg);
    let strips = [
        small_gray_jpeg(8, 2, &[15; 16]),
        small_gray_jpeg(8, 2, &[200; 16]),
    ];
    let expected = strips
        .iter()
        .flat_map(|s| independently_decode_gray_jpeg(s))
        .collect::<Vec<_>>();
    let mut decoder = Decoder::new(Cursor::new(jpeg_tiff_fixture(8, 4, 2, &strips, None))).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, budget, || Ok(())).unwrap();
    assert!(matches!(
        page.codec,
        crate::pdf::TiffStreamCodec::Flate {
            predictor: true,
            invert: false
        }
    ));
    assert_eq!(inflate_up_filtered(spool.get_ref(), 8, 4, 1), expected);
}
#[test]
fn streamed_jpeg_tiff_assembles_abbreviated_tables_without_reencoding() {
    let jpeg = small_gray_jpeg(8, 4, &(0..32).map(|v| (v * 7) as u8).collect::<Vec<_>>());
    let mut tables = vec![0xff, 0xd8];
    let mut abbreviated = vec![0xff, 0xd8];
    let mut pos = 2usize;
    while pos < jpeg.len() {
        let marker = jpeg[pos + 1];
        if marker == 0xda {
            abbreviated.extend_from_slice(&jpeg[pos..]);
            break;
        }
        let len = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        let end = pos + 2 + len;
        if matches!(marker, 0xdb | 0xc4 | 0xdd) {
            tables.extend_from_slice(&jpeg[pos..end]);
        } else {
            abbreviated.extend_from_slice(&jpeg[pos..end]);
        }
        pos = end;
    }
    tables.extend_from_slice(&[0xff, 0xd9]);
    let source = jpeg_tiff_fixture(8, 4, 4, &[abbreviated], Some(&tables));
    let mut decoder = Decoder::new(Cursor::new(source)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 16 * 1024 * 1024, || Ok(()))
            .unwrap();
    assert!(matches!(
        page.codec,
        crate::pdf::TiffStreamCodec::Jpeg {
            color_transform: None
        }
    ));
    assert_eq!(
        independently_decode_gray_jpeg(spool.get_ref()),
        independently_decode_gray_jpeg(&jpeg)
    );
}
#[test]
fn streamed_partial_bottom_planar_tiles_keep_all_rgb_channels() {
    let (w, h, tile) = (19u32, 17u32, 16u32);
    for compression in [1u16, 5, 8, 32773] {
        let mut out = Cursor::new(Vec::new());
        let mut enc = TiffEncoder::new(&mut out).unwrap();
        let mut dir = enc.image_directory().unwrap();
        let mut offsets = Vec::new();
        let mut counts = Vec::new();
        for channel in 0..3 {
            for y in [0, tile] {
                for x in [0, tile] {
                    let mut bytes = Vec::new();
                    for j in 0..tile {
                        for i in 0..tile {
                            let (px, py) = (x + i, y + j);
                            bytes.push(if px < w && py < h {
                                (px + py * w + channel * 19) as u8
                            } else {
                                255
                            });
                        }
                    }
                    let stored = match compression {
                        1 => bytes,
                        5 => weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                            .encode(&bytes)
                            .unwrap(),
                        8 => {
                            use std::io::Write as _;
                            let mut z = flate2::write::ZlibEncoder::new(
                                Vec::new(),
                                flate2::Compression::fast(),
                            );
                            z.write_all(&bytes).unwrap();
                            z.finish().unwrap()
                        }
                        _ => {
                            let mut compact = Vec::new();
                            for row in bytes.chunks_exact(tile as usize) {
                                compact.push(tile as u8 - 1);
                                compact.extend_from_slice(row);
                            }
                            compact
                        }
                    };
                    offsets
                        .push(u32::try_from(dir.write_data(stored.as_slice()).unwrap()).unwrap());
                    counts.push(stored.len() as u32);
                }
            }
        }
        dir.write_tag(Tag::ImageWidth, w).unwrap();
        dir.write_tag(Tag::ImageLength, h).unwrap();
        dir.write_tag(Tag::BitsPerSample, &[8u16, 8, 8][..])
            .unwrap();
        dir.write_tag(Tag::Compression, compression).unwrap();
        dir.write_tag(Tag::PhotometricInterpretation, 2u16).unwrap();
        dir.write_tag(Tag::SamplesPerPixel, 3u16).unwrap();
        dir.write_tag(Tag::PlanarConfiguration, 2u16).unwrap();
        dir.write_tag(Tag::TileWidth, tile).unwrap();
        dir.write_tag(Tag::TileLength, tile).unwrap();
        dir.write_tag(Tag::TileOffsets, &offsets[..]).unwrap();
        dir.write_tag(Tag::TileByteCounts, &counts[..]).unwrap();
        dir.finish().unwrap();
        let mut decoder = Decoder::new(Cursor::new(out.into_inner())).unwrap();
        let mut spill = Cursor::new(Vec::new());
        let page =
            decode_streamed_tiff_frame(&mut decoder, &mut spill, None, 16 * 1024 * 1024, || Ok(()))
                .unwrap();
        assert!(matches!(page.color_space, crate::pdf::TiffColorSpace::Rgb));
        let expected = (0..w * h)
            .flat_map(|i| [i as u8, (i + 19) as u8, (i + 38) as u8])
            .collect::<Vec<_>>();
        assert_eq!(
            inflate_up_filtered(spill.get_ref(), w as usize, h as usize, 3),
            expected,
            "compression {compression}"
        );
    }
}
#[test]
fn streamed_tiled_g4_has_one_exact_bilevel_image() {
    let (w, h, tile) = (19u32, 17u32, 16u32);
    let mut out = Cursor::new(Vec::new());
    let mut enc = TiffEncoder::new(&mut out).unwrap();
    let mut dir = enc.image_directory().unwrap();
    let mut offsets = Vec::new();
    let mut counts = Vec::new();
    for y in [0, tile] {
        for x in [0, tile] {
            let mut packed = vec![0u8; (tile * tile / 8) as usize];
            for j in 0..tile {
                for i in 0..tile {
                    let (px, py) = (x + i, y + j);
                    if px < w && py < h && (px / 3 + py / 5) % 2 == 0 {
                        packed[(j * tile / 8 + i / 8) as usize] |= 0x80 >> (i % 8);
                    }
                }
            }
            let stored =
                evb_image_codecs::bilevel::encode_ccitt_g4_unverified(&packed, tile, tile).unwrap();
            offsets.push(u32::try_from(dir.write_data(stored.as_slice()).unwrap()).unwrap());
            counts.push(stored.len() as u32);
        }
    }
    dir.write_tag(Tag::ImageWidth, w).unwrap();
    dir.write_tag(Tag::ImageLength, h).unwrap();
    dir.write_tag(Tag::BitsPerSample, 1u16).unwrap();
    dir.write_tag(Tag::Compression, 4u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, 0u16).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, 1u16).unwrap();
    dir.write_tag(Tag::TileWidth, tile).unwrap();
    dir.write_tag(Tag::TileLength, tile).unwrap();
    dir.write_tag(Tag::TileOffsets, &offsets[..]).unwrap();
    dir.write_tag(Tag::TileByteCounts, &counts[..]).unwrap();
    dir.finish().unwrap();
    let mut decoder = Decoder::new(Cursor::new(out.into_inner())).unwrap();
    let mut spill = Cursor::new(Vec::new());
    let page = decode_streamed_tiff_frame(
        &mut decoder,
        &mut spill,
        None,
        2 * 1024 * 1024 + 64 * 1024,
        || Ok(()),
    )
    .unwrap();
    assert!(matches!(page.codec, crate::pdf::TiffStreamCodec::CcittG4));
    let stride = (w as usize).div_ceil(8);
    let mut pixels = vec![0; stride * h as usize];
    decode_g4_rows_slice(spill.get_ref(), w, stride, &mut pixels).unwrap();
    for y in 0..h {
        for x in 0..w {
            assert_eq!(
                pixels[y as usize * stride + x as usize / 8] & (0x80 >> (x % 8)) != 0,
                (x / 3 + y / 5) % 2 == 0
            );
        }
    }
}
#[test]
fn bounded_tiff_lzw_rows_preserve_samples_and_reject_early_end() {
    let pixels = (0..131 * 129).map(|v| (v * 13) as u8).collect::<Vec<_>>();
    let stored = weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
        .encode(&pixels)
        .unwrap();
    let mut row = vec![0; 131];
    let mut actual = Vec::new();
    lzw_tiff_rows(
        Cursor::new(stored.as_slice()).take(stored.len() as u64),
        &mut row,
        129,
        |row| {
            actual.extend_from_slice(row);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(actual, pixels);
    assert!(lzw_tiff_rows(
        Cursor::new(stored.as_slice()).take((stored.len() - 4) as u64),
        &mut row,
        129,
        |_| Ok(())
    )
    .is_err());
}

/// A one-pixel BigTIFF with only one stored byte. A damaged directory can
/// advertise a much larger tile or array without supplying the actual data.
fn padded_palette(tile_width: u32, oversized: Option<Tag>, second: bool) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new_big(&mut out).unwrap();
    if second {
        encoder
            .write_image::<colortype::Gray8>(1, 1, &[42])
            .unwrap();
    }
    let mut dir = encoder.image_directory().unwrap();
    let off = dir.write_data(&[0u8][..]).unwrap();
    dir.write_tag(Tag::ImageWidth, 1u32).unwrap();
    dir.write_tag(Tag::ImageLength, 1u32).unwrap();
    dir.write_tag(Tag::BitsPerSample, 8u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, 3u16).unwrap();
    dir.write_tag(Tag::TileWidth, tile_width).unwrap();
    dir.write_tag(Tag::TileLength, 16u32).unwrap();
    dir.write_tag(Tag::TileOffsets, off).unwrap();
    dir.write_tag(Tag::TileByteCounts, 1u64).unwrap();
    dir.write_tag(Tag::ColorMap, &[0u16; 768][..]).unwrap();
    if let Some(tag) = oversized {
        let kind = if tag == Tag::ColorMap {
            Type::SHORT
        } else {
            Type::LONG8
        };
        let entry = tiff::decoder::ifd::Entry::new_u64(kind, 4_000_000, [0; 8]);
        dir.extend_from(&[(tag, entry)].into_iter().collect());
    }
    dir.finish().unwrap();
    out.into_inner()
}

#[test]
fn one_visible_pixel_still_needs_the_full_stored_palette_row() {
    let bytes = padded_palette(1 << 27, None, false);
    let probe = |budget| {
        probe_tiff_frames(
            Cursor::new(&bytes),
            "tile.tif",
            1,
            1,
            budget,
            |_| {},
            || Ok(()),
        )
    };
    let error = probe(64 << 20).err().expect("128 MiB row must not fit");
    assert_eq!(
        error.downcast_ref::<crate::NativeError>().unwrap().code,
        crate::NativeErrorCode::TooLarge
    );
    assert!(error.to_string().contains("palette row"));
    // Only probe the metadata. No tile bytes are decoded in either case.
    let frames = probe(256 << 20).unwrap();
    assert!(frames[0].estimated_peak_bytes > 128 << 20);
}

#[test]
fn palette_tag_counts_are_checked_before_reading_the_values() {
    for tag in [Tag::TileOffsets, Tag::TileByteCounts, Tag::ColorMap] {
        for second in [false, true] {
            let bytes = padded_palette(16, Some(tag), second);
            let mut page = 0;
            let error = probe_tiff_frames(
                Cursor::new(&bytes),
                "tile.tif",
                1000,
                2,
                64 << 20,
                |index| page = index + 1,
                || Ok(()),
            )
            .err()
            .expect("impossible count");
            assert_eq!(page, if second { 2 } else { 1 });
            if tag == Tag::ColorMap {
                assert!(error.to_string().contains("palette length"), "{error}");
            } else {
                assert_eq!(
                    error.downcast_ref::<crate::NativeError>().unwrap().code,
                    crate::NativeErrorCode::TooLarge
                );
                assert!(error.to_string().contains("tag values"), "{error}");
            }
        }
    }
}

#[test]
fn streamed_tiled_palette_lzw_preserves_visible_indices() {
    let (w, h, tile) = (19u32, 17u32, 16u32);
    let map = [0u16, 65535, 0, 65535, 0, 0, 65535, 65535, 0, 0, 0, 65535];
    let mut out = Cursor::new(Vec::new());
    let mut enc = TiffEncoder::new(&mut out).unwrap();
    let mut dir = enc.image_directory().unwrap();
    let mut offsets = Vec::new();
    let mut counts = Vec::new();
    for y in [0, tile] {
        for x in [0, tile] {
            let mut packed = vec![0u8; (tile * tile / 4) as usize];
            for j in 0..tile {
                for i in 0..tile {
                    let (px, py) = (x + i, y + j);
                    let index = if px < w && py < h {
                        (px + py * 3) % 4
                    } else {
                        3
                    };
                    packed[(j * tile / 4 + i / 4) as usize] |= (index as u8) << (6 - 2 * (i % 4));
                }
            }
            let stored = weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                .encode(&packed)
                .unwrap();
            offsets.push(u32::try_from(dir.write_data(stored.as_slice()).unwrap()).unwrap());
            counts.push(stored.len() as u32);
        }
    }
    dir.write_tag(Tag::ImageWidth, w).unwrap();
    dir.write_tag(Tag::ImageLength, h).unwrap();
    dir.write_tag(Tag::BitsPerSample, 2u16).unwrap();
    dir.write_tag(Tag::Compression, 5u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, 3u16).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, 1u16).unwrap();
    dir.write_tag(Tag::TileWidth, tile).unwrap();
    dir.write_tag(Tag::TileLength, tile).unwrap();
    dir.write_tag(Tag::TileOffsets, &offsets[..]).unwrap();
    dir.write_tag(Tag::TileByteCounts, &counts[..]).unwrap();
    dir.write_tag(Tag::ColorMap, &map[..]).unwrap();
    dir.finish().unwrap();
    let mut decoder = Decoder::new(Cursor::new(out.into_inner())).unwrap();
    let mut spill = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spill, None, 16 * 1024 * 1024, || Ok(()))
            .unwrap();
    assert!(matches!(
        page.color_space,
        crate::pdf::TiffColorSpace::Indexed(_)
    ));
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&spill.get_ref()[..])
        .read_to_end(&mut raw)
        .unwrap();
    let stride = (w as usize * 2).div_ceil(8);
    assert_eq!(raw.len(), stride * h as usize);
    for y in 0..h {
        for x in 0..w {
            assert_eq!(
                (raw[y as usize * stride + x as usize / 4] >> (6 - 2 * (x % 4))) & 3,
                ((x + y * 3) % 4) as u8
            );
        }
    }
}

#[test]
fn streamed_g4_single_partial_tile_does_not_paint_padding() {
    let (w, h, tile) = (9u32, 9u32, 16u32);
    let mut packed = vec![0u8; (tile * tile / 8) as usize];
    for row in packed.chunks_exact_mut(2) {
        row[1] = 0b00000011;
    }
    let stored =
        evb_image_codecs::bilevel::encode_ccitt_g4_unverified(&packed, tile, tile).unwrap();
    let mut out = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut out).unwrap();
    let mut dir = encoder.image_directory().unwrap();
    let offset = u32::try_from(dir.write_data(stored.as_slice()).unwrap()).unwrap();
    dir.write_tag(Tag::ImageWidth, w).unwrap();
    dir.write_tag(Tag::ImageLength, h).unwrap();
    dir.write_tag(Tag::BitsPerSample, 1u16).unwrap();
    dir.write_tag(Tag::Compression, 4u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, 0u16).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, 1u16).unwrap();
    dir.write_tag(Tag::TileWidth, tile).unwrap();
    dir.write_tag(Tag::TileLength, tile).unwrap();
    dir.write_tag(Tag::TileOffsets, &[offset][..]).unwrap();
    dir.write_tag(Tag::TileByteCounts, &[stored.len() as u32][..])
        .unwrap();
    dir.finish().unwrap();
    let mut decoder = Decoder::new(Cursor::new(out.into_inner())).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page = decode_streamed_tiff_frame(
        &mut decoder,
        &mut spool,
        None,
        2 * 1024 * 1024 + 64 * 1024,
        || Ok(()),
    )
    .unwrap();
    assert!(matches!(page.codec, crate::pdf::TiffStreamCodec::CcittG4));
    let stride = (w as usize).div_ceil(8);
    let mut pixels = vec![0u8; stride * h as usize];
    decode_g4_rows_slice(spool.get_ref(), w, stride, &mut pixels).unwrap();
    assert_eq!(pixels, vec![0; stride * h as usize]);
}

#[test]
fn tiff_read_window_preserves_nearby_bytes_and_eof_across_logical_seeks() {
    use std::cell::Cell;
    use std::io::{self, Read, Seek, SeekFrom};
    struct CountReads<'a>(Cursor<Vec<u8>>, &'a Cell<usize>);
    impl Read for CountReads<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.1.set(self.1.get() + 1);
            self.0.read(bytes)
        }
    }
    impl Seek for CountReads<'_> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.0.seek(pos)
        }
    }
    let bytes: Vec<u8> = (0..(2 * 64 * 1024 + 7)).map(|x| (x % 251) as u8).collect();
    let reads = Cell::new(0);
    let mut cached = TiffReader::new(CountReads(Cursor::new(bytes.clone()), &reads)).unwrap();
    let mut got = [0u8; 7];
    cached.seek(SeekFrom::Start(123)).unwrap();
    cached.read_exact(&mut got).unwrap();
    assert_eq!(&got, &bytes[123..130]);
    assert_eq!(reads.get(), 1);
    assert_eq!(cached.seek(SeekFrom::End(0)).unwrap(), bytes.len() as u64);
    assert_eq!(cached.read(&mut got).unwrap(), 0);
    cached.seek(SeekFrom::Start(17)).unwrap();
    cached.read_exact(&mut got).unwrap();
    assert_eq!(&got, &bytes[17..24]);
    assert_eq!(reads.get(), 1);
    cached.seek(SeekFrom::Start(65533)).unwrap();
    cached.read_exact(&mut got).unwrap();
    assert_eq!(&got, &bytes[65533..65540]);
    assert_eq!(reads.get(), 2);
    cached.seek(SeekFrom::End(-4)).unwrap();
    assert_eq!(cached.read(&mut got).unwrap(), 4);
    assert_eq!(&got[..4], &bytes[bytes.len() - 4..]);
    assert_eq!(cached.read(&mut got).unwrap(), 0);
    assert!(cached.seek(SeekFrom::Start(0)).is_ok());
    assert!(cached.seek(SeekFrom::Current(-1)).is_err());
}

struct Layout {
    bits: u16,
    channels: u16,
    photo: u16,
    predictor: u16,
    fill_order: u16,
    /// Rows of a strip, or the edge of a square tile.
    rows: u32,
    tiled: bool,
}

/// A little-endian TIFF frame of `width` x `height` from its already stored chunks.
fn stored_fixture(
    (width, height): (u32, u32),
    layout: &Layout,
    compression: u16,
    stored: &[Vec<u8>],
    colors: Option<&[u16]>,
) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut out).unwrap();
    let mut dir = encoder.image_directory().unwrap();
    let mut offsets = Vec::new();
    let mut counts = Vec::new();
    for chunk in stored {
        offsets.push(u32::try_from(dir.write_data(chunk.as_slice()).unwrap()).unwrap());
        counts.push(chunk.len() as u32);
    }
    let bits = vec![layout.bits; usize::from(layout.channels)];
    dir.write_tag(Tag::ImageWidth, width).unwrap();
    dir.write_tag(Tag::ImageLength, height).unwrap();
    dir.write_tag(Tag::BitsPerSample, &bits[..]).unwrap();
    dir.write_tag(Tag::Compression, compression).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, layout.photo)
        .unwrap();
    dir.write_tag(Tag::FillOrder, layout.fill_order).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, layout.channels)
        .unwrap();
    dir.write_tag(Tag::PlanarConfiguration, 1u16).unwrap();
    dir.write_tag(Tag::Predictor, layout.predictor).unwrap();
    if layout.tiled {
        dir.write_tag(Tag::TileWidth, layout.rows).unwrap();
        dir.write_tag(Tag::TileLength, layout.rows).unwrap();
        dir.write_tag(Tag::TileOffsets, &offsets[..]).unwrap();
        dir.write_tag(Tag::TileByteCounts, &counts[..]).unwrap();
    } else {
        dir.write_tag(Tag::RowsPerStrip, layout.rows).unwrap();
        dir.write_tag(Tag::StripOffsets, &offsets[..]).unwrap();
        dir.write_tag(Tag::StripByteCounts, &counts[..]).unwrap();
    }
    if let Some(colors) = colors {
        dir.write_tag(Tag::ColorMap, colors).unwrap();
    }
    dir.finish().unwrap();
    out.into_inner()
}

fn refusal(bytes: &[u8]) -> String {
    let limit = 16 * 1024 * 1024;
    probe_tiff_frames(
        Cursor::new(bytes),
        "scan.tif",
        1_000_000,
        1,
        limit,
        |_| {},
        || Ok(()),
    )
    .err()
    .expect("the frame is refused")
    .to_string()
}

#[test]
fn a_refused_tiff_names_its_reason_in_plain_words() {
    for (compression, planar, position, reason) in [
        (7u16, true, 1u16, "its JPEG colors are stored separately"),
        (7, false, 2, "its JPEG colors do not sit in the middle between the pixels (cosited YCbCr)"),
        (6, false, 1, "it uses the old form of JPEG compression"),
        (5, false, 1, "its colors are stored as brightness and color difference (YCbCr) without JPEG compression"),
    ] {
        let mut out = Cursor::new(Vec::new());
        let mut encoder = TiffEncoder::new(&mut out).unwrap();
        let mut dir = encoder.image_directory().unwrap();
        let planes = if planar { 3 } else { 1 };
        let size = 16 * 16 * 3 / planes;
        let offsets: Vec<u32> = (0..planes)
            .map(|_| u32::try_from(dir.write_data(&vec![0u8; size][..]).unwrap()).unwrap())
            .collect();
        let counts = vec![size as u32; planes];
        dir.write_tag(Tag::ImageWidth, 16u32).unwrap();
        dir.write_tag(Tag::ImageLength, 16u32).unwrap();
        dir.write_tag(Tag::BitsPerSample, &[8u16; 3][..]).unwrap();
        dir.write_tag(Tag::Compression, compression).unwrap();
        dir.write_tag(Tag::PhotometricInterpretation, 6u16)
            .unwrap();
        dir.write_tag(Tag::SamplesPerPixel, 3u16).unwrap();
        dir.write_tag(Tag::PlanarConfiguration, if planar { 2u16 } else { 1 })
            .unwrap();
        dir.write_tag(Tag::Unknown(531), position).unwrap();
        dir.write_tag(Tag::RowsPerStrip, 16u32).unwrap();
        dir.write_tag(Tag::StripOffsets, &offsets[..]).unwrap();
        dir.write_tag(Tag::StripByteCounts, &counts[..]).unwrap();
        dir.finish().unwrap();
        assert_eq!(
            refusal(&out.into_inner()),
            format!("scan.tif: this TIFF cannot be read, because {reason}")
        );
    }
}

fn compress_tiff_chunk(compression: u16, bytes: &[u8]) -> Vec<u8> {
    match compression {
        1 => bytes.to_vec(),
        5 => weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
            .encode(bytes)
            .unwrap(),
        8 => {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(bytes).unwrap();
            z.finish().unwrap()
        }
        32773 => bytes
            .chunks(128)
            .flat_map(|run| {
                std::iter::once(run.len() as u8 - 1)
                    .chain(run.iter().copied())
                    .collect::<Vec<_>>()
            })
            .collect(),
        other => panic!("no encoder for compression {other}"),
    }
}

/// The samples of every row as PDF reads them (black is zero, 16-bit samples big-endian), the bits
/// below the last pixel cleared.
fn streamed_samples(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = Decoder::new(Cursor::new(bytes))?;
    let plan = tiff_stream_plan(&mut decoder, 16 * 1024 * 1024, || Ok(()))?
        .ok_or("the frame is not streamed")?;
    let tail = plan.width * u32::from(plan.bits) * u32::from(plan.channels) % 8;
    let mut samples = Vec::new();
    stream_tiff_rows(
        &mut decoder,
        &plan,
        || Ok(()),
        |row| {
            samples.extend_from_slice(row);
            if tail != 0 {
                *samples.last_mut().unwrap() &= 0xffu8 << (8 - tail);
            }
            Ok(())
        },
    )?;
    Ok(samples)
}

const SIZE: (u32, u32) = (35, 37);

/// Rows of noise as `layout` stores them, `height` of them, with the samples expected back.
fn noise(layout: &Layout, width: u32, height: u32) -> (Vec<Vec<u8>>, Vec<u8>) {
    let per_pixel = u32::from(layout.bits) * u32::from(layout.channels);
    let stride = (width * per_pixel).div_ceil(8) as usize;
    let mut state = 0x1234_5678u32;
    let mut expected = Vec::new();
    let rows = (0..height)
        .map(|_| {
            let mut row: Vec<u8> = (0..stride)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 24) as u8
                })
                .collect();
            let tail = width * per_pixel % 8;
            if tail != 0 {
                *row.last_mut().unwrap() &= 0xffu8 << (8 - tail);
            }
            let start = expected.len();
            expected.extend_from_slice(&row);
            if layout.photo == 0 {
                expected[start..].iter_mut().for_each(|byte| *byte = !*byte);
                if tail != 0 {
                    *expected.last_mut().unwrap() &= 0xffu8 << (8 - tail);
                }
            }
            // `row` holds big-endian samples; the file is little-endian.
            let channels = usize::from(layout.channels);
            if layout.bits == 16 {
                let samples: Vec<u16> = row
                    .chunks_exact(2)
                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                    .collect();
                for (i, bytes) in row.chunks_exact_mut(2).enumerate() {
                    let before = if layout.predictor == 2 && i >= channels {
                        samples[i - channels]
                    } else {
                        0
                    };
                    bytes.copy_from_slice(&samples[i].wrapping_sub(before).to_le_bytes());
                }
            } else if layout.predictor == 2 {
                for i in (channels..row.len()).rev() {
                    row[i] = row[i].wrapping_sub(row[i - channels]);
                }
            }
            row
        })
        .collect();
    (rows, expected)
}

const KINDS: [(u16, u16, u16); 14] = [
    (1, 1, 1),
    (1, 1, 0),
    (2, 1, 1),
    (2, 1, 0),
    (4, 1, 1),
    (4, 1, 0),
    (8, 1, 1),
    (8, 1, 0),
    (16, 1, 1),
    (16, 1, 0),
    (8, 3, 2),
    (16, 3, 2),
    (8, 4, 5),
    (16, 4, 5),
];

#[test]
fn every_strip_kind_keeps_each_sample_however_its_writer_ends_a_strip() {
    for (bits, channels, photo) in KINDS {
        for compression in [1u16, 5, 8, 32773] {
            for predictor in [1u16, 2] {
                if predictor == 2 && (bits < 8 || !matches!(compression, 5 | 8)) {
                    continue;
                }
                for rows in [SIZE.1, 16, 1] {
                    for fill_order in [1u16, 2] {
                        let layout = Layout {
                            bits,
                            channels,
                            photo,
                            predictor,
                            fill_order,
                            rows,
                            tiled: false,
                        };
                        let (source, mut expected) = noise(&layout, SIZE.0, 48);
                        let stride = source[0].len();
                        expected.truncate(stride * SIZE.1 as usize);
                        for ending in ["exact", "padded", "full last strip", "no end code"] {
                            if ending == "no end code" && compression != 5 {
                                continue;
                            }
                            let kept = if ending == "full last strip" && rows == 16 {
                                48
                            } else {
                                SIZE.1 as usize
                            };
                            let stored: Vec<Vec<u8>> = source[..kept]
                                .chunks(rows as usize)
                                .map(|strip| {
                                    let mut stored =
                                        compress_tiff_chunk(compression, &strip.concat());
                                    match ending {
                                        "padded" => stored.extend([0, 0x5a, 0]),
                                        "no end code" => {
                                            stored.pop();
                                        }
                                        _ => {}
                                    }
                                    if fill_order == 2 {
                                        stored.iter_mut().for_each(|b| *b = b.reverse_bits());
                                    }
                                    stored
                                })
                                .collect();
                            let bytes = stored_fixture(SIZE, &layout, compression, &stored, None);
                            let actual = streamed_samples(&bytes).unwrap_or_else(|error| {
                                panic!(
                                    "{bits} bit x{channels} photometric {photo} compression \
                                     {compression} predictor {predictor} rows {rows} fill \
                                     {fill_order} {ending}: {error}"
                                )
                            });
                            assert!(
                                actual == expected,
                                "{bits} bit x{channels} photometric {photo} compression \
                                 {compression} predictor {predictor} rows {rows} fill \
                                 {fill_order} {ending}: samples differ"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_strip_that_ends_before_its_last_row_is_refused() {
    for compression in [1u16, 5, 8, 32773] {
        let layout = Layout {
            bits: 8,
            channels: 1,
            photo: 1,
            predictor: 1,
            fill_order: 1,
            rows: SIZE.1,
            tiled: false,
        };
        let (source, _) = noise(&layout, SIZE.0, SIZE.1 - 1);
        let stored = [compress_tiff_chunk(compression, &source.concat())];
        let bytes = stored_fixture(SIZE, &layout, compression, &stored, None);
        assert!(streamed_samples(&bytes).is_err(), "{compression}");
    }
}

#[test]
fn every_tile_kind_keeps_each_sample() {
    const EDGE: u32 = 16;
    for (bits, channels, photo) in KINDS {
        for compression in [1u16, 5, 8, 32773] {
            let mut layout = Layout {
                bits,
                channels,
                photo,
                predictor: 1,
                fill_order: 1,
                rows: EDGE,
                tiled: true,
            };
            let (across, down) = (SIZE.0.div_ceil(EDGE), SIZE.1.div_ceil(EDGE));
            let (rows, padded) = noise(&layout, across * EDGE, down * EDGE);
            let per_pixel = usize::from(bits * channels);
            let tile = EDGE as usize * per_pixel / 8;
            let stored: Vec<Vec<u8>> = (0..(across * down) as usize)
                .map(|index| {
                    let (x, y) = (index % across as usize, index / across as usize);
                    let raw: Vec<u8> = rows[y * EDGE as usize..][..EDGE as usize]
                        .iter()
                        .flat_map(|row| row[x * tile..][..tile].to_vec())
                        .collect();
                    compress_tiff_chunk(compression, &raw)
                })
                .collect();
            let stride = (SIZE.0 as usize * per_pixel).div_ceil(8);
            let tail = SIZE.0 as usize * per_pixel % 8;
            let expected: Vec<u8> = padded
                .chunks_exact(rows[0].len())
                .take(SIZE.1 as usize)
                .flat_map(|row| {
                    let mut row = row[..stride].to_vec();
                    if tail != 0 {
                        *row.last_mut().unwrap() &= 0xffu8 << (8 - tail);
                    }
                    row
                })
                .collect();
            let bytes = stored_fixture(SIZE, &layout, compression, &stored, None);
            let actual = streamed_samples(&bytes).unwrap_or_else(|error| {
                panic!("{bits} bit x{channels} photometric {photo} tiles {compression}: {error}")
            });
            assert!(
                actual == expected,
                "{bits} bit x{channels} photometric {photo} tiles {compression}: samples differ"
            );
            layout.fill_order = 2;
            let reversed: Vec<Vec<u8>> = stored
                .iter()
                .map(|tile| tile.iter().map(|b| b.reverse_bits()).collect())
                .collect();
            let bytes = stored_fixture(SIZE, &layout, compression, &reversed, None);
            assert_eq!(streamed_samples(&bytes).unwrap(), expected);
        }
    }
}

#[test]
fn a_padded_whole_page_deflate_stream_is_written_again_instead_of_copied() {
    let layout = Layout {
        bits: 8,
        channels: 1,
        photo: 1,
        predictor: 1,
        fill_order: 1,
        rows: SIZE.1,
        tiled: false,
    };
    let (rows, expected) = noise(&layout, SIZE.0, SIZE.1);
    let exact = compress_tiff_chunk(8, &rows.concat());
    let mut padded = exact.clone();
    padded.extend([0, 0]);
    for (stored, copied) in [(exact.clone(), true), (padded, false)] {
        let bytes = stored_fixture(SIZE, &layout, 8, &[stored], None);
        let mut decoder = Decoder::new(Cursor::new(bytes)).unwrap();
        let mut spool = Cursor::new(Vec::new());
        let page =
            decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 8 * 1024 * 1024, || Ok(()))
                .unwrap();
        assert_eq!(spool.get_ref() == &exact, copied);
        assert!(matches!(
            page.codec,
            TiffStreamCodec::Flate { predictor, invert: false } if predictor != copied
        ));
        if !copied {
            assert_eq!(
                inflate_up_filtered(spool.get_ref(), SIZE.0 as usize, SIZE.1 as usize, 1),
                expected
            );
        }
    }
}

#[test]
fn a_palette_of_8_bit_colours_keeps_its_brightness() {
    let map = [0u16, 200, 0, 255, 0, 100, 128, 255, 0, 0, 64, 255];
    let layout = Layout {
        bits: 2,
        channels: 1,
        photo: 3,
        predictor: 1,
        fill_order: 2,
        rows: 2,
        tiled: false,
    };
    let stored = [vec![0x1bu8.reverse_bits(), 0xe4u8.reverse_bits()]];
    let bytes = stored_fixture((4, 2), &layout, 1, &stored, Some(&map));
    let mut decoder = Decoder::new(Cursor::new(bytes)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 8 * 1024 * 1024, || Ok(()))
            .unwrap();
    let TiffColorSpace::Indexed(lut) = page.color_space else {
        panic!("expected an indexed page");
    };
    assert_eq!(lut, [0, 0, 0, 200, 100, 0, 0, 128, 64, 255, 255, 255]);
    let mut indices = Vec::new();
    flate2::read::ZlibDecoder::new(&spool.get_ref()[..])
        .read_to_end(&mut indices)
        .unwrap();
    assert_eq!(indices, [0x1b, 0xe4]);
}

#[test]
fn one_palette_entry_above_255_in_any_channel_keeps_the_map_at_16_bits() {
    let small = [0u16, 200, 0, 255, 0, 100, 128, 255, 0, 0, 64, 255];
    let decode = |map: &[u16]| {
        let mut decoder = Decoder::new(Cursor::new(palette_stream_fixture(map))).unwrap();
        let mut spool = Cursor::new(Vec::new());
        let page =
            decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 8 * 1024 * 1024, || Ok(()))
                .unwrap();
        (page, spool.into_inner())
    };
    let (page, _) = decode(&small);
    let TiffColorSpace::Indexed(lut) = page.color_space else {
        panic!("expected an 8-bit map");
    };
    assert_eq!(lut, [0, 0, 0, 200, 100, 0, 0, 128, 64, 255, 255, 255]);
    for entry in [3, 7, 11] {
        let mut map = small;
        map[entry] = 256;
        let (page, spool) = decode(&map);
        assert!(matches!(page.color_space, TiffColorSpace::Rgb), "{entry}");
        assert_eq!(page.bits_per_component, 16);
        let expected = [0usize, 1, 2, 3, 3, 2, 1, 0]
            .into_iter()
            .flat_map(|i| [map[i], map[4 + i], map[8 + i]])
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>();
        assert_eq!(inflate_up_filtered(&spool, 8, 2, 3), expected, "{entry}");
    }
}

#[test]
fn jpeg_strips_may_be_padded_and_the_last_one_full_height() {
    let mut strips = [
        small_gray_jpeg(8, 8, &(0..64).map(|v| v * 3).collect::<Vec<_>>()),
        small_gray_jpeg(8, 8, &(0..64).map(|v| 255 - v * 3).collect::<Vec<_>>()),
    ];
    let mut expected = strips
        .iter()
        .flat_map(|strip| independently_decode_gray_jpeg(strip))
        .collect::<Vec<_>>();
    expected.truncate(8 * 12);
    strips[0].push(0);
    let bytes = jpeg_tiff_fixture(8, 12, 8, &strips, None);
    let mut decoder = Decoder::new(Cursor::new(bytes)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    decode_streamed_tiff_frame(&mut decoder, &mut spool, None, 16 * 1024 * 1024, || Ok(()))
        .unwrap();
    assert_eq!(inflate_up_filtered(spool.get_ref(), 8, 12, 1), expected);
}

#[test]
fn colour_jpeg_strips_keep_their_scan_or_its_exact_pixels() {
    let encode = |phase: usize| {
        let pixels: Vec<u8> = (0..16 * 8 * 3).map(|v| (v * 5 + phase) as u8).collect();
        let mut bytes = Vec::new();
        jpeg_encoder::Encoder::new(&mut bytes, 90)
            .encode(&pixels, 16, 8, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        bytes
    };
    let strips = [encode(0), encode(91)];
    let budget = 16 * 1024 * 1024;
    let layout = Layout {
        bits: 8,
        channels: 3,
        photo: 6,
        predictor: 1,
        fill_order: 1,
        rows: 8,
        tiled: false,
    };

    let one = stored_fixture((16, 8), &layout, 7, &strips[..1], None);
    let frames =
        probe_tiff_frames(Cursor::new(&one), "colour", 1, 1, budget, |_| {}, || Ok(())).unwrap();
    assert!(frames[0].streamed);
    let mut decoder = Decoder::new(Cursor::new(one)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, budget, || Ok(())).unwrap();
    assert!(matches!(
        page.codec,
        TiffStreamCodec::Jpeg {
            color_transform: Some(true)
        }
    ));
    assert_eq!(spool.into_inner(), strips[0]);

    let expected: Vec<u8> = strips
        .iter()
        .flat_map(|strip| {
            let options = zune_jpeg::zune_core::options::DecoderOptions::default()
                .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGB);
            zune_jpeg::JpegDecoder::new_with_options(Cursor::new(strip), options)
                .decode()
                .unwrap()
        })
        .collect();
    let two = stored_fixture((16, 16), &layout, 7, &strips, None);
    let mut decoder = Decoder::new(Cursor::new(two)).unwrap();
    let mut spool = Cursor::new(Vec::new());
    let page =
        decode_streamed_tiff_frame(&mut decoder, &mut spool, None, budget, || Ok(())).unwrap();
    assert!(matches!(page.color_space, TiffColorSpace::Rgb));
    assert_eq!(inflate_up_filtered(spool.get_ref(), 16, 16, 3), expected);
}
