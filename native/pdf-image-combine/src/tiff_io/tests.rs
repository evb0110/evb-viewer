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
    assert_eq!(pages[0].dpi_x, 300.0);
    assert_eq!(pages[0].dpi_y, 300.0);
    assert_eq!(pages[0].color_space, "DeviceRGB");
    match &pages[0].payload {
        ImagePayload::RawFlate {
            data,
            decode_params,
            ..
        } => {
            assert!(!data.is_empty());
            assert!(decode_params.contains("/Colors 3"));
            assert!(decode_params.contains("/Columns 2"));
        }
        ImagePayload::Jpeg { .. } | ImagePayload::Jpx { .. } | ImagePayload::Bilevel { .. } => {
            panic!("expected flate payload")
        }
    }

    let _ = fs::remove_file(input_path);
}

#[test]
fn applies_tiff_orientation_before_building_pdf_page() {
    let bytes = tiff_with_axes::<colortype::RGB8>(&[255, 0, 0, 0, 255, 0], 2, 1, 6);
    let page = read_tiff_pdf_pages_from_bytes(&bytes, 100, None, 1)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!((page.width, page.height), (1, 2));
    assert_eq!((page.dpi_x, page.dpi_y), (150.0, 300.0));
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
        read_tiff_dpi_axes(&mut decoder, 1, f64::from(crate::DEFAULT_DPI))
    };
    let below_one = || Rational { n: 2, d: 5 };

    assert_eq!(
        dpi_axes(Rational { n: 300, d: 1 }, below_one()),
        Some((300.0, 300.0))
    );
    assert_eq!(
        dpi_axes(below_one(), Rational { n: 200, d: 1 }),
        Some((200.0, 200.0))
    );
    assert_eq!(dpi_axes(below_one(), below_one()), None);
    assert_eq!(
        dpi_axes(Rational { n: 204, d: 1 }, Rational { n: 98, d: 1 }),
        Some((204.0, 98.0))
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
        error.to_string().contains("Unsupported TIFF color type")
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
        error.to_string().contains("Only unsigned TIFF samples"),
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
        bits: 8,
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
        bits: 8,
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
    assert!(err.contains("frame 3"), "{err}");
    #[cfg(not(target_family = "wasm"))]
    assert_eq!(
        probe_tiff_pdf_peak_bytes_from_bytes(&cyclic, 1_000_000, DEFAULT_MAX_TIFF_FRAMES),
        0
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn tiff_worker_budget_includes_every_frame_and_retained_stream() {
    let mut book = Vec::new();
    {
        let mut enc = TiffEncoder::new(Cursor::new(&mut book)).unwrap();
        for _ in 0..3 {
            enc.write_image::<colortype::Gray8>(128, 128, &[128; 128 * 128])
                .unwrap();
        }
    }
    let weight = probe_tiff_weight(&book, u64::MAX).unwrap();
    assert!(weight >= book.len() as u64 + 6 * 128 * 128);
    assert_eq!(probe_tiff_weight(&book, weight), Some(weight));
    assert_eq!(probe_tiff_weight(&book, weight - 1), None);
}

#[test]
fn rgb16_strips_keep_low_bytes_and_predictor_across_deflate_blocks() {
    let path = temp_tiff_path("rgb16");
    // This noise leaves a full output buffer during sync flush in flate2 1.1.10.
    let (w, h) = (1077u32, 1331);
    let samples: Vec<_> = (0..w * h * 3)
        .map(|i| {
            let x = i.wrapping_mul(2_654_435_761);
            let y = (x ^ (x >> 16)).wrapping_mul(2_246_822_519);
            (y >> 29) as u16 * 257
        })
        .collect();
    {
        let mut encoder = TiffEncoder::new(File::create(&path).unwrap()).unwrap();
        let mut image = encoder.new_image::<colortype::RGB16>(w, h).unwrap();
        image.rows_per_strip(32).unwrap();
        image.write_data(&samples).unwrap();
        encoder
            .write_image::<colortype::Gray16>(2, 1, &[0x1234, 0xabcd])
            .unwrap();
    }
    let pool = scan_primitives::parallel::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let file = File::open(&path).unwrap();
    let source = (file.try_clone().unwrap(), pool);
    let count = visit_tiff_pdf_pages_from_reader(
        file,
        Some(&source),
        "rgb16",
        10_000_000,
        None,
        2,
        None,
        |page| {
            let ImagePayload::RawFlate { bits: 16, data, .. } = page.payload else {
                panic!("expected a 16-bit image")
            };
            if page.color_space == "DeviceGray" {
                assert_eq!(
                    inflate_up_filtered(&data, 2, 1, 2),
                    [0x12, 0x34, 0xab, 0xcd]
                );
                return Ok(());
            }
            assert_eq!(
                inflate_up_filtered(&data, w as usize, h as usize, 6),
                samples
                    .iter()
                    .flat_map(|v| v.to_be_bytes())
                    .collect::<Vec<_>>()
            );
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(count, 2);
    fs::remove_file(path).unwrap();
}
