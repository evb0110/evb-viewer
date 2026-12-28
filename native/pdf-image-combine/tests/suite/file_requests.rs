#[path = "../../../test-support/external_tool.rs"]
mod external_tool;

use std::{
    env, fs,
    fs::File,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use evb_native_support::NativeErrorEnvelope;
use evb_pdf_image_combine::{
    write_pdf, FramePolicy, ImageCompression, ImageProcessing, ImageSpec, InputSource, PageSpec,
    PdfBuildOptions, PdfPageSize, PdfPageSpec, Result,
};
use jpeg_encoder::{ColorType, Encoder as JpegEncoder};

#[test]
fn file_sources_match_in_memory_pdf_bytes() {
    let first_path = temp_path("stream-first").with_extension("ppm");
    let second_path = temp_path("stream-second").with_extension("ppm");
    let output_path = temp_path("stream-output").with_extension("pdf");
    let first = b"P6\n1 1\n255\n\xff\0\0";
    let second = b"P6\n1 1\n255\n\0\xff\0";
    fs::write(&first_path, first).unwrap();
    fs::write(&second_path, second).unwrap();

    write_pdf(
        File::create(&output_path).unwrap(),
        [file_image(&first_path), file_image(&second_path)],
        &PdfBuildOptions::default(),
        |_| {},
    )
    .unwrap();

    let expected = write_pdf(
        Vec::new(),
        [
            image_bytes("first.ppm", first),
            image_bytes("second.ppm", second),
        ],
        &PdfBuildOptions::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(fs::read(&output_path).unwrap(), expected);

    remove_files([&first_path, &second_path, &output_path]);
}

#[test]
fn grayscale_binarization_writes_one_bit_page_with_clean_paper_and_retained_ink() {
    use std::io::Read;

    use fax::{
        decoder::{decode_g4, pels},
        Color,
    };
    use flate2::read::ZlibDecoder;

    const WIDTH: usize = 256;
    const HEIGHT: usize = 192;
    let input_path = temp_path("bw-gray").with_extension("pgm");
    // Connected, text-like strokes on gray paper, with ample blank margins.
    let stroke = |x: usize, y: usize| {
        (48..56).contains(&x) && (48..144).contains(&y)
            || (48..112).contains(&x) && (88..96).contains(&y)
            || (104..112).contains(&x) && (48..144).contains(&y)
            || (152..160).contains(&x) && (48..144).contains(&y)
            || (152..208).contains(&x) && (48..56).contains(&y)
            || (152..208).contains(&x) && (136..144).contains(&y)
    };
    let mut pgm = format!("P5\n{WIDTH} {HEIGHT}\n255\n").into_bytes();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            pgm.push(if stroke(x, y) { 40 } else { 220 });
        }
    }
    fs::write(&input_path, pgm).unwrap();
    let pdf = build_bilevel(&input_path, 96.0, 72.0).unwrap();
    let text = String::from_utf8_lossy(&pdf);
    assert_eq!(text.matches("/Type /Page ").count(), 1);
    assert!(text.contains("/Count 1"));
    assert!(text.contains("/MediaBox [0 0 96.0000 72.0000]"));

    // Read the actual emitted image, without assuming which lossless codec won.
    let image_marker = b"/Subtype /Image";
    assert_eq!(
        pdf.windows(image_marker.len())
            .filter(|part| *part == image_marker)
            .count(),
        1
    );
    let image_start = pdf
        .windows(image_marker.len())
        .position(|part| part == image_marker)
        .unwrap();
    let stream_start = image_start
        + pdf[image_start..]
            .windows(8)
            .position(|part| part == b"\nstream\n")
            .unwrap()
        + 8;
    let dictionary = std::str::from_utf8(&pdf[image_start..stream_start]).unwrap();
    assert!(dictionary.contains("/BitsPerComponent 1"));
    assert!(dictionary.contains("/ColorSpace /DeviceGray"));
    assert!(dictionary.contains("/Width 256 /Height 192"));
    let length: usize = dictionary
        .split("/Length ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let encoded = &pdf[stream_start..stream_start + length];
    let row_stride = WIDTH.div_ceil(8);
    let bitmap = if dictionary.contains("/JBIG2Decode") {
        assert!(!dictionary.contains("/Decode [1 0]"));
        let decoded =
            jbig2_codec::decode_pdf_generic(encoded, jbig2_codec::DecodeLimits::default()).unwrap();
        assert_eq!(
            (decoded.width, decoded.height),
            (WIDTH as u32, HEIGHT as u32)
        );
        decoded.rows
    } else {
        assert!(
            dictionary.contains("/Decode [1 0]"),
            "black bits must render as ink"
        );
        if dictionary.contains("/CCITTFaxDecode") {
            assert!(dictionary.contains("/BlackIs1 true"));
            let mut bitmap = vec![0; row_stride * HEIGHT];
            let mut row = 0;
            assert!(decode_g4(
                encoded.iter().copied(),
                WIDTH as u32,
                Some(HEIGHT as u32),
                |transitions| {
                    for (x, color) in pels(transitions, WIDTH as u32).enumerate() {
                        if color == Color::Black {
                            bitmap[row * row_stride + x / 8] |= 1 << (7 - x % 8);
                        }
                    }
                    row += 1;
                }
            )
            .is_some());
            assert_eq!(row, HEIGHT);
            bitmap
        } else {
            assert!(
                dictionary.contains("/FlateDecode"),
                "unexpected bilevel encoding: {dictionary}"
            );
            let mut bitmap = Vec::new();
            ZlibDecoder::new(encoded).read_to_end(&mut bitmap).unwrap();
            bitmap
        }
    };
    assert_eq!(bitmap.len(), row_stride * HEIGHT);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            // Check interiors of paper and strokes. Binarization may move their
            // edges, but it must neither erase ink cores nor dirty blank paper.
            let expected = stroke(x, y);
            let interior = (x.saturating_sub(2)..=(x + 2).min(WIDTH - 1)).all(|near_x| {
                (y.saturating_sub(2)..=(y + 2).min(HEIGHT - 1))
                    .all(|near_y| stroke(near_x, near_y) == expected)
            });
            if interior {
                let ink = bitmap[y * row_stride + x / 8] & (1 << (7 - x % 8)) != 0;
                assert_eq!(ink, expected, "wrong decoded ink at ({x}, {y})");
            }
        }
    }
    remove_files([&input_path]);
}

#[test]
fn grayscale_binarization_rejects_three_channel_ppm() {
    let input_path = temp_path("bw-rgb").with_extension("ppm");
    fs::write(&input_path, b"P6\n1 1\n255\n\xdc\xdc\xdc").unwrap();
    let error = build_bilevel(&input_path, 72.0, 72.0).unwrap_err();
    assert!(
        error.to_string().contains("grayscale (PGM) render"),
        "{error}"
    );
    remove_files([&input_path]);
}

#[test]
fn rejects_oversized_netpbm_dimensions() {
    let input_path = temp_path("oversized-input").with_extension("ppm");
    fs::write(&input_path, b"P6\n1001 1000\n255\n").unwrap();
    let error = build_file_image(&input_path, 1_000_000).unwrap_err();
    assert_eq!(
        NativeErrorEnvelope::from_error(error.as_ref())
            .code
            .to_string(),
        "too-large"
    );
    remove_files([&input_path]);
}

#[test]
fn rejects_oversized_jpeg_and_jp2_dimensions_before_pdf_output() {
    let fixtures = [
        ("jpg", oversized_jpeg(2_000, 2_000)),
        ("jp2", oversized_jp2(2_000, 2_000)),
    ];

    for (extension, bytes) in fixtures {
        let input_path = temp_path("oversized-dimensions").with_extension(extension);
        fs::write(&input_path, bytes).unwrap();

        let error = build_file_image(&input_path, 1_000_000).unwrap_err();
        assert_eq!(
            NativeErrorEnvelope::from_error(error.as_ref())
                .code
                .to_string(),
            "too-large",
            "{extension}: {error}"
        );
        remove_files([&input_path]);
    }
}

#[test]
fn rejects_jpeg_with_header_but_no_decodable_scan() {
    let input_path = temp_path("fake-jpeg").with_extension("jpg");
    fs::write(&input_path, oversized_jpeg(1, 1)).unwrap();

    let error = build_file_image(&input_path, PdfBuildOptions::default().max_pixels).unwrap_err();
    assert_eq!(
        NativeErrorEnvelope::from_error(error.as_ref())
            .code
            .to_string(),
        "native-failure"
    );
    assert!(
        error
            .to_string()
            .contains("JPEG scan data is not decodable"),
        "{error}"
    );
    remove_files([&input_path]);
}

#[test]
fn rejects_jp2_with_header_but_no_codestream() {
    let input_path = temp_path("fake-jp2").with_extension("jp2");
    fs::write(&input_path, oversized_jp2(1, 1)).unwrap();

    let error = build_file_image(&input_path, PdfBuildOptions::default().max_pixels).unwrap_err();
    assert_eq!(
        NativeErrorEnvelope::from_error(error.as_ref())
            .code
            .to_string(),
        "native-failure"
    );
    assert!(
        error
            .to_string()
            .contains("JPEG 2000 payload is not decodable"),
        "{error}"
    );
    remove_files([&input_path]);
}

#[test]
fn accepts_decodable_jpeg_and_compatible_jp2() {
    for (label, extension, bytes) in [
        ("jpeg-gray", "jpg", valid_gray_jpeg()),
        ("jpeg-rgb", "jpg", valid_rgb_jpeg()),
        ("jp2-gray", "jp2", valid_gray_jp2()),
        ("jp2-rgb", "jp2", valid_rgb_jp2()),
    ] {
        let input_path = temp_path(label).with_extension(extension);
        let output_path = temp_path(&format!("{label}-output")).with_extension("pdf");
        fs::write(&input_path, bytes).unwrap();

        let pdf = build_file_image(&input_path, PdfBuildOptions::default().max_pixels).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        fs::write(&output_path, pdf).unwrap();

        {
            let render_prefix = temp_path("valid-image-render");
            let render = Command::new(external_tool::tool_path(
                "PDFTOPPM_PATH",
                "poppler",
                "pdftoppm",
            ))
            .args(["-singlefile", "-scale-to-x", "1", "-scale-to-y", "1"])
            .arg(&output_path)
            .arg(&render_prefix)
            .output()
            .unwrap();
            assert!(
                render.status.success(),
                "{label}: {}",
                String::from_utf8_lossy(&render.stderr),
            );
            let render_path = render_prefix.with_extension("ppm");
            assert!(fs::read(&render_path)
                .unwrap()
                .starts_with(b"P6\n1 1\n255\n"));
            remove_files([&render_path]);
        }

        remove_files([&input_path, &output_path]);
    }
}

#[test]
fn rejects_unsupported_cmyk_and_ycck_jpegs_at_metadata_admission() {
    for (label, bytes) in [
        ("cmyk-jpeg", valid_cmyk_jpeg()),
        ("ycck-jpeg", valid_ycck_jpeg()),
    ] {
        let input_path = temp_path(label).with_extension("jpg");
        fs::write(&input_path, bytes).unwrap();

        let error =
            build_file_image(&input_path, PdfBuildOptions::default().max_pixels).unwrap_err();
        assert_eq!(
            NativeErrorEnvelope::from_error(error.as_ref())
                .code
                .to_string(),
            "native-failure",
            "{label}: {error}"
        );
        assert_eq!(error.to_string(), "Unsupported JPEG component count: 4");
        remove_files([&input_path]);
    }
}

#[test]
fn rejects_truncated_mismatched_and_unsupported_image_inputs() {
    for (label, extension, bytes, expected_code) in [
        (
            "truncated-jpeg",
            "jpg",
            vec![0xff, 0xd8, 0xff, 0xc0, 0x00],
            "native-failure",
        ),
        (
            "truncated-jp2",
            "jp2",
            b"\0\0\0\x0cjP  \r\n\x87\n\0\0".to_vec(),
            "native-failure",
        ),
        (
            "png-named-jpeg",
            "jpg",
            b"\x89PNG\r\n\x1a\nnot-a-jpeg".to_vec(),
            "native-failure",
        ),
        ("jpeg-named-png", "png", valid_gray_jpeg(), "native-failure"),
        (
            "corrupt-jp2-tile",
            "jp2",
            corrupt_jp2_tile_data(),
            "native-failure",
        ),
        (
            "mismatched-jp2-components",
            "jp2",
            mismatched_jp2_component_count(),
            "native-failure",
        ),
        (
            "unsupported-gif",
            "gif",
            b"GIF89a\x01\0\x01\0".to_vec(),
            "native-failure",
        ),
    ] {
        let input_path = temp_path(label).with_extension(extension);
        fs::write(&input_path, bytes).unwrap();

        let error =
            build_file_image(&input_path, PdfBuildOptions::default().max_pixels).unwrap_err();
        assert_eq!(
            NativeErrorEnvelope::from_error(error.as_ref())
                .code
                .to_string(),
            expected_code,
            "{label}: {error}"
        );
        remove_files([&input_path]);
    }
}

fn oversized_jpeg(width: u16, height: u16) -> Vec<u8> {
    let [width_high, width_low] = width.to_be_bytes();
    let [height_high, height_low] = height.to_be_bytes();
    vec![
        0xff,
        0xd8,
        0xff,
        0xc0,
        0x00,
        0x0b,
        8,
        height_high,
        height_low,
        width_high,
        width_low,
        0x01,
        0x01,
        0x11,
        0x00,
        0xff,
        0xda,
        0x00,
        0x08,
        0x01,
        0x01,
        0x00,
        0x00,
        0x3f,
        0x00,
        0x11,
        0xff,
        0xd9,
    ]
}

fn oversized_jp2(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\0\0\0\x0cjP  \r\n\x87\n".to_vec();
    bytes.extend_from_slice(&30u32.to_be_bytes());
    bytes.extend_from_slice(b"jp2h");
    bytes.extend_from_slice(&22u32.to_be_bytes());
    bytes.extend_from_slice(b"ihdr");
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&3u16.to_be_bytes());
    bytes.extend_from_slice(&[7, 7, 0, 0]);
    bytes
}

fn valid_gray_jpeg() -> Vec<u8> {
    encode_jpeg(&[0x80], ColorType::Luma)
}

fn valid_rgb_jpeg() -> Vec<u8> {
    encode_jpeg(&[0x10, 0x20, 0x30], ColorType::Rgb)
}

fn valid_cmyk_jpeg() -> Vec<u8> {
    encode_jpeg(&[0x10, 0x20, 0x30, 0x40], ColorType::Cmyk)
}

fn valid_ycck_jpeg() -> Vec<u8> {
    encode_jpeg(&[0x10, 0x20, 0x30, 0x40], ColorType::CmykAsYcck)
}

fn encode_jpeg(pixel: &[u8], color_type: ColorType) -> Vec<u8> {
    encode_jpeg_with_dimensions(pixel, 1, 1, color_type)
}

fn encode_jpeg_with_dimensions(
    pixel: &[u8],
    width: u16,
    height: u16,
    color_type: ColorType,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    JpegEncoder::new(&mut bytes, 90)
        .encode(pixel, width, height, color_type)
        .unwrap();
    bytes
}

fn valid_gray_jp2() -> Vec<u8> {
    // OpenJPEG 2.5.4 fixture generated from a 1x1 PGM with:
    // opj_compress -n 1 -i one.pgm -o one.jp2
    const HEX: &str = concat!(
        "0000000c6a5020200d0a870a00000014667479706a703220000000006a703220",
        "0000002d6a703268000000166968647200000001000000010001070700000000",
        "000f636f6c7201000000000011000000846a703263ff4fff510029000000000001",
        "000000010000000000000000000000010000000100000000000000000001070101",
        "ff52000c00000001000004040001ff5c00044040ff640025000143726561746564",
        "206279204f70656e4a5045472076657273696f6e20322e352e34ff90000a000000",
        "0000120001ff93cfb40400ffd9",
    );
    decode_hex(HEX)
}

fn valid_rgb_jp2() -> Vec<u8> {
    // OpenJPEG 2.5.4 fixture generated from a 1x1 PPM with:
    // opj_compress -n 1 -i one.ppm -o one.jp2
    const HEX: &str = concat!(
        "0000000c6a5020200d0a870a00000014667479706a703220000000006a703220",
        "0000002d6a703268000000166968647200000001000000010003070700000000",
        "000f636f6c7201000000000010000000926a703263ff4fff51002f0000000000",
        "01000000010000000000000000000000010000000100000000000000000003",
        "070101070101070101ff52000c00000001010004040001ff5c00044040ff6400",
        "25000143726561746564206279204f70656e4a5045472076657273696f6e2032",
        "2e352e34ff90000a00000000001a0001ff93cfb40408c3e70204c3e70207ffd9",
    );
    decode_hex(HEX)
}

fn corrupt_jp2_tile_data() -> Vec<u8> {
    let mut bytes = valid_gray_jp2();
    let tile_data = bytes
        .windows(2)
        .position(|window| window == [0xff, 0x93])
        .unwrap()
        + 2;
    bytes[tile_data..tile_data + 4].fill(0);
    bytes
}

fn mismatched_jp2_component_count() -> Vec<u8> {
    let mut bytes = valid_rgb_jp2();
    let image_header_type = bytes
        .windows(4)
        .position(|window| window == b"ihdr")
        .unwrap();
    bytes[image_header_type + 12..image_header_type + 14].copy_from_slice(&1u16.to_be_bytes());
    bytes
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert_eq!(
        hex.len() % 2,
        0,
        "hex fixture must contain complete byte pairs"
    );
    hex.as_bytes()
        .chunks_exact(2)
        .map(|digits| u8::from_str_radix(std::str::from_utf8(digits).unwrap(), 16).unwrap())
        .collect()
}

#[test]
#[should_panic(expected = "hex fixture must contain complete byte pairs")]
fn hex_fixture_decoder_rejects_an_odd_length() {
    decode_hex("000");
}

fn image_bytes<'a>(file_name: &'a str, data: &'a [u8]) -> PageSpec<InputSource<'a>> {
    PageSpec::Image {
        page_size: None,
        placement: None,
        rotation_degrees: 0,
        image: ImageSpec {
            source: InputSource::Bytes { file_name, data },
            compression: ImageCompression::Auto,
            processing: ImageProcessing::None,
            size_guardrail: None,
        },
        frames: FramePolicy::All,
    }
}

#[test]
fn file_source_streams_padded_single_frame_tiff() {
    use tiff::encoder::{colortype, TiffEncoder};

    let dir = temp_path("compact-manifest-padded-tiff");
    fs::create_dir_all(&dir).unwrap();

    let tiff_path = dir.join("padded-single-frame.tiff");
    {
        let mut file = File::create(&tiff_path).unwrap();
        {
            let mut encoder = TiffEncoder::new(&mut file).unwrap();
            encoder
                .write_image::<colortype::RGB8>(
                    2,
                    2,
                    &[255, 0, 0, 0, 255, 0, 0, 0, 255, 16, 32, 48],
                )
                .unwrap();
        }
        // Sparse-pad the TIFF while keeping the IFD and strip valid.
        file.set_len(17 * 1024 * 1024).unwrap();
    }

    let pdf = write_pdf(
        Vec::new(),
        [image_with(
            &tiff_path,
            Some(PdfPageSize {
                width_points: 72.,
                height_points: 72.,
            }),
            ImageProcessing::None,
            FramePolicy::ExactlyOne,
        )],
        &PdfBuildOptions {
            worker_threads: 2,
            ..PdfBuildOptions::default()
        },
        |_| {},
    )
    .unwrap();
    assert!(pdf.starts_with(b"%PDF-"));
    let text = String::from_utf8_lossy(&pdf);
    assert!(text.contains("/Count 1"));
    assert!(text.contains("/Width 2 /Height 2"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn image_combine_emits_pdf_15_header_for_jp2_and_pdf_14_for_jpeg_and_png() {
    let jp2_bytes = valid_rgb_jp2();
    let jpeg_bytes = valid_rgb_jpeg();
    let png_bytes = evb_raster_io::write_png(
        Vec::new(),
        evb_raster_io::PixelBuffer::Rgb {
            width: 1,
            height: 1,
            stride: 3,
            data: &[0x10, 0x20, 0x30],
        },
    )
    .unwrap();

    let options = PdfBuildOptions::default();
    let jp2_pdf = write_pdf(
        Vec::new(),
        [image_bytes("sample.jp2", &jp2_bytes)],
        &options,
        |_| {},
    )
    .unwrap();
    assert!(jp2_pdf.starts_with(b"%PDF-1.5\n"));
    assert!(String::from_utf8_lossy(&jp2_pdf).contains("/Filter /JPXDecode"));

    let jpeg_pdf = write_pdf(
        Vec::new(),
        [image_bytes("sample.jpg", &jpeg_bytes)],
        &options,
        |_| {},
    )
    .unwrap();
    assert!(jpeg_pdf.starts_with(b"%PDF-1.4\n"));
    assert!(String::from_utf8_lossy(&jpeg_pdf).contains("/Filter /DCTDecode"));

    let png_pdf = write_pdf(
        Vec::new(),
        [image_bytes("sample.png", &png_bytes)],
        &options,
        |_| {},
    )
    .unwrap();
    assert!(png_pdf.starts_with(b"%PDF-1.4\n"));
    assert!(String::from_utf8_lossy(&png_pdf).contains("/Filter /FlateDecode"));

    // Verify file-backed inputs emits matching PDF headers for .jp2, .jpg, and .png inputs.
    for (label, extension, bytes, expected_header) in [
        ("jp2-header", "jp2", jp2_bytes, b"%PDF-1.5\n".as_slice()),
        ("jpg-header", "jpg", jpeg_bytes, b"%PDF-1.4\n".as_slice()),
        ("png-header", "png", png_bytes, b"%PDF-1.4\n".as_slice()),
    ] {
        let input_path = temp_path(label).with_extension(extension);
        fs::write(&input_path, bytes).unwrap();
        let pdf = build_file_image(&input_path, options.max_pixels).unwrap();
        assert!(
            pdf.starts_with(expected_header),
            "{label} expected header {:?}, got {:?}",
            String::from_utf8_lossy(expected_header),
            String::from_utf8_lossy(&pdf[..pdf.len().min(16)])
        );
        remove_files([&input_path]);
    }
}

fn build_file_image(path: &Path, max_pixels: u64) -> Result<Vec<u8>> {
    write_pdf(
        Vec::new(),
        [file_image(path)],
        &PdfBuildOptions {
            max_pixels,
            ..PdfBuildOptions::default()
        },
        |_| {},
    )
}

fn build_bilevel(path: &Path, width_points: f64, height_points: f64) -> Result<Vec<u8>> {
    let size = PdfPageSize {
        width_points,
        height_points,
    };
    write_pdf(
        Vec::new(),
        [image_with(
            path,
            Some(size),
            ImageProcessing::BlackAndWhite,
            FramePolicy::ExactlyOne,
        )],
        &PdfBuildOptions::default(),
        |_| {},
    )
}

fn file_image(path: &Path) -> PdfPageSpec<'static> {
    image_with(path, None, ImageProcessing::None, FramePolicy::All)
}

fn image_with(
    path: &Path,
    page_size: Option<PdfPageSize>,
    processing: ImageProcessing,
    frames: FramePolicy,
) -> PdfPageSpec<'static> {
    PageSpec::Image {
        page_size,
        placement: None,
        rotation_degrees: 0,
        image: ImageSpec {
            source: InputSource::File {
                label: path.to_path_buf(),
                file: File::open(path).unwrap(),
            },
            compression: ImageCompression::Auto,
            processing,
            size_guardrail: None,
        },
        frames,
    }
}

fn temp_path(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    env::temp_dir().join(format!(
        "evb-pdf-image-combine-{label}-{}-{nanos}",
        std::process::id()
    ))
}

fn remove_files<const N: usize>(paths: [&PathBuf; N]) {
    for path in paths {
        let _ = fs::remove_file(path);
    }
}

fn picture_pdf(name: &str, data: &[u8]) -> Vec<u8> {
    let options = PdfBuildOptions::default();
    write_pdf(Vec::new(), [image_bytes(name, data)], &options, |_| {}).unwrap()
}

#[test]
fn relative_tiff_density_preserves_shape() {
    use tiff::encoder::{colortype, Rational, TiffEncoder};
    use tiff::tags::{ResolutionUnit, Tag};
    for (orientation, absent, w, h, x, y, size) in [
        (1u16, false, 6, 2, 200, 100, "3.0000 2.0000"),
        (6, false, 6, 2, 200, 100, "2.0000 3.0000"),
        (1, true, 204, 98, 204, 98, "72.0000 72.0000"),
        (1, false, 6, 2, 21, 1, "6.0000 2.0000"),
        (1, false, 6, 2, 1, 21, "6.0000 2.0000"),
        (1, false, 6, 2, 20, 1, "0.3000 2.0000"),
        (1, false, 6, 2, 1, 20, "120.0000 2.0000"),
    ] {
        let mut bytes = std::io::Cursor::new(Vec::new());
        let mut enc = TiffEncoder::new(&mut bytes).unwrap();
        let mut im = enc.new_image::<colortype::Gray8>(w, h).unwrap();
        im.encoder()
            .write_tag(Tag::Orientation, orientation)
            .unwrap();
        im.resolution_unit(ResolutionUnit::None);
        im.x_resolution(Rational { n: x, d: 1 });
        im.y_resolution(Rational { n: y, d: 1 });
        im.write_data(&vec![128; (w * h) as usize]).unwrap();
        let mut data = bytes.into_inner();
        if absent {
            // Rename ResolutionUnit to an unknown tag without moving the strip.
            let pos = data
                .windows(8)
                .position(|w| w == [40, 1, 3, 0, 1, 0, 0, 0])
                .unwrap();
            data[pos] = 41;
        }
        let pdf = picture_pdf("ratio.tif", &data);
        assert!(
            String::from_utf8_lossy(&pdf).contains(&format!("/MediaBox [0 0 {size}]")),
            "{x}:{y}"
        );
    }
}

#[test]
fn jp2_capture_precedes_display_and_keeps_colour() {
    for icc in [false, true] {
        let mut data = valid_rgb_jp2();
        let mut boxes = Vec::new();
        if icc {
            let profile = include_bytes!("../../../hayro-jpeg2000/assets/ProPhoto-v2-micro.icc");
            boxes.extend_from_slice(&(11 + profile.len() as u32).to_be_bytes());
            boxes.extend_from_slice(b"colr\x02\0\0");
            boxes.extend_from_slice(profile);
        } else {
            boxes.extend_from_slice(&data[62..77]);
        }
        let count = if icc { 2u32 } else { 1 };
        boxes.extend_from_slice(&(8 + 18 * count).to_be_bytes());
        boxes.extend_from_slice(b"res ");
        for kind in [b"resd", b"resc"].into_iter().take(count as usize) {
            boxes.extend_from_slice(&18u32.to_be_bytes());
            boxes.extend_from_slice(kind);
            boxes.extend_from_slice(&[
                0,
                20,
                0,
                1,
                0,
                10,
                0,
                1,
                3,
                if kind == b"resc" { 3 } else { 2 },
            ]);
        }
        data[32..36].copy_from_slice(&(30 + boxes.len() as u32).to_be_bytes());
        data.splice(62..77, boxes);
        let pdf = picture_pdf("scan.jp2", &data);
        assert!(pdf.windows(data.len()).any(|w| w == data));
        let text = String::from_utf8_lossy(&pdf);
        let width = if icc { "0.2835" } else { "2.8346" };
        assert!(text.contains(&format!("/MediaBox [0 0 {width} 0.1417]")));
        assert_eq!(text.contains("/ICCBased"), icc);
        assert!(!text.contains("/ColorSpace /DeviceRGB"));
    }
}
