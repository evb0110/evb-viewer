#[path = "../../../test-support/external_tool.rs"]
mod external_tool;

use std::{
    env, fs,
    fs::File,
    path::{Path, PathBuf},
    process::{self, Command},
    time::{SystemTime, UNIX_EPOCH},
};

use evb_pdf_image_combine::{
    write_pdf, FramePolicy, ImageCompression, ImageProcessing, ImageSpec, InputSource, PageSpec,
    PdfBuildOptions, PDF_COMBINE_MAX_OUTPUT_BYTES,
};
use jpeg_encoder::{ColorType, Encoder as JpegEncoder};

#[test]
fn cli_streaming_path_matches_the_core_without_vec_staging() {
    let first_path = temp_path("stream-first").with_extension("ppm");
    let second_path = temp_path("stream-second").with_extension("ppm");
    let output_path = temp_path("stream-output").with_extension("pdf");
    let first = b"P6\n1 1\n255\n\xff\0\0";
    let second = b"P6\n1 1\n255\n\0\xff\0";
    fs::write(&first_path, first).unwrap();
    fs::write(&second_path, second).unwrap();

    let status = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .args(["--output", output_path.to_str().unwrap(), "--"])
        .args([&first_path, &second_path])
        .status()
        .unwrap();
    assert!(status.success());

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
fn cli_uses_the_file_backed_output_capability_for_large_results() {
    let input_path = temp_path("large-output-input").with_extension("jpg");
    let memory_output_path = temp_path("large-output-memory").with_extension("pdf");
    let file_backed_output_path = temp_path("large-output-file-backed").with_extension("pdf");
    fs::write(&input_path, large_valid_jpeg()).unwrap();
    let input = input_path.to_str().unwrap();
    let inputs = std::iter::repeat_n(input, 32);
    let configured_limit = u64::MAX.to_string();

    let memory_output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .env_remove("EVB_PDF_COMBINE_OUTPUT_MODE")
        .env("EVB_PDF_COMBINE_MAX_OUTPUT_BYTES", &configured_limit)
        .args(["--output", memory_output_path.to_str().unwrap(), "--"])
        .args(inputs.clone())
        .output()
        .unwrap();
    assert!(!memory_output.status.success());
    let memory_error: serde_json::Value = serde_json::from_slice(&memory_output.stderr).unwrap();
    assert_eq!(memory_error["code"], "too-large");
    assert!(!memory_output_path.exists());

    let file_backed_output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .env("EVB_PDF_COMBINE_OUTPUT_MODE", "file-backed")
        .env("EVB_PDF_COMBINE_MAX_OUTPUT_BYTES", &configured_limit)
        .args(["--output", file_backed_output_path.to_str().unwrap(), "--"])
        .args(inputs)
        .output()
        .unwrap();
    assert!(
        file_backed_output.status.success(),
        "{}",
        String::from_utf8_lossy(&file_backed_output.stderr)
    );
    let output_bytes = fs::read(&file_backed_output_path).unwrap();
    assert!(output_bytes.starts_with(b"%PDF-"));
    assert!(output_bytes.len() as u64 > PDF_COMBINE_MAX_OUTPUT_BYTES);

    remove_files([&input_path, &memory_output_path, &file_backed_output_path]);
}

#[test]
fn cli_streams_jsonl_compact_manifest_without_staging_all_pages() {
    let first_path = temp_path("jsonl-first").with_extension("ppm");
    let second_path = temp_path("jsonl-second").with_extension("ppm");
    let manifest_path = temp_path("jsonl-manifest").with_extension("jsonl");
    let output_path = temp_path("jsonl-output").with_extension("pdf");
    fs::write(&first_path, b"P6\n1 1\n255\n\xff\0\0").unwrap();
    fs::write(&second_path, b"P6\n1 1\n255\n\0\xff\0").unwrap();
    fs::write(
        &manifest_path,
        format!(
            "{{\"format\":\"evb-pdf-image-combine-jsonl\",\"schemaVersion\":1,\"pageCount\":2}}\nimage\t72\t72\t{}\nimage\t72\t72\t{}\n",
            first_path.display(),
            second_path.display(),
        ),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .env("EVB_PDF_COMBINE_MAX_PAGES", "2")
        .args([
            "--output",
            output_path.to_str().unwrap(),
            "--compact-manifest",
        ])
        .arg(&manifest_path)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(fs::read(&output_path).unwrap().starts_with(b"%PDF-"));
    remove_files([&first_path, &second_path, &manifest_path, &output_path]);
}

#[test]
fn image_bw_manifest_writes_one_bit_page_with_clean_paper_and_retained_ink() {
    use std::io::Read;

    use fax::{
        decoder::{decode_g4, pels},
        Color,
    };
    use flate2::read::ZlibDecoder;

    const WIDTH: usize = 256;
    const HEIGHT: usize = 192;
    let input_path = temp_path("bw-gray").with_extension("pgm");
    let manifest_path = temp_path("bw-manifest").with_extension("tsv");
    let output_path = temp_path("bw-output").with_extension("pdf");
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
    fs::write(
        &manifest_path,
        format!("image-bw\t96\t72\t{}\n", input_path.display()),
    )
    .unwrap();
    let result = run_bw_manifest(&manifest_path, &output_path);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pdf = fs::read(&output_path).unwrap();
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
    remove_files([&input_path, &manifest_path, &output_path]);
}

#[test]
fn image_bw_manifest_rejects_three_channel_ppm() {
    let input_path = temp_path("bw-rgb").with_extension("ppm");
    let manifest_path = temp_path("bw-rgb-manifest").with_extension("tsv");
    let output_path = temp_path("bw-rgb-output").with_extension("pdf");
    fs::write(&input_path, b"P6\n1 1\n255\n\xdc\xdc\xdc").unwrap();
    fs::write(
        &manifest_path,
        format!("image-bw\t72\t72\t{}\n", input_path.display()),
    )
    .unwrap();
    let result = run_bw_manifest(&manifest_path, &output_path);
    assert!(!result.status.success());
    let error: serde_json::Value = serde_json::from_slice(&result.stderr).unwrap();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("grayscale (PGM) render"),
        "{error}"
    );
    assert!(!output_path.exists());
    remove_files([&input_path, &manifest_path, &output_path]);
}

#[test]
fn image_bw_manifest_rejects_wrong_field_counts() {
    let manifest_path = temp_path("bw-fields").with_extension("tsv");
    let output_path = temp_path("bw-fields-output").with_extension("pdf");
    for line in ["image-bw\t72\t72", "image-bw\t72\t72\t/missing.pgm\textra"] {
        fs::write(&manifest_path, line).unwrap();
        let result = run_bw_manifest(&manifest_path, &output_path);
        assert!(!result.status.success(), "accepted malformed line: {line}");
        let error: serde_json::Value = serde_json::from_slice(&result.stderr).unwrap();
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("Invalid compact manifest field count on line 1"),
            "{error}"
        );
        assert!(!output_path.exists());
    }
    remove_files([&manifest_path, &output_path]);
}

fn run_bw_manifest(manifest: &Path, output: &Path) -> process::Output {
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .arg("--output")
        .arg(output)
        .arg("--compact-manifest")
        .arg(manifest)
        .output()
        .unwrap()
}

#[test]
fn cli_preserves_existing_output_and_removes_temporary_on_late_failure() {
    let valid_path = temp_path("late-valid").with_extension("ppm");
    let invalid_path = temp_path("late-invalid").with_extension("ppm");
    let output_path = temp_path("late-output").with_extension("pdf");
    fs::write(&valid_path, b"P6\n1 1\n255\n\xff\0\0").unwrap();
    fs::write(&invalid_path, b"invalid").unwrap();
    fs::write(&output_path, b"existing-output").unwrap();

    let status = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .args(["--output", output_path.to_str().unwrap(), "--"])
        .args([&valid_path, &invalid_path])
        .status()
        .unwrap();
    assert!(!status.success());
    assert_eq!(fs::read(&output_path).unwrap(), b"existing-output");
    assert_no_sibling_temporary(&output_path);

    remove_files([&valid_path, &invalid_path, &output_path]);
}

#[test]
fn cli_preserves_existing_output_for_oversized_input() {
    let input_path = temp_path("oversized-input").with_extension("ppm");
    let output_path = temp_path("oversized-output").with_extension("pdf");
    fs::write(&input_path, b"P6\n1001 1000\n255\n").unwrap();
    fs::write(&output_path, b"existing-output").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .env("EVB_PDF_COMBINE_MAX_IMAGE_PIXELS", "1000000")
        .args(["--output", output_path.to_str().unwrap(), "--"])
        .arg(&input_path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let envelope: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(envelope["code"], "too-large");
    assert_eq!(fs::read(&output_path).unwrap(), b"existing-output");
    assert_no_sibling_temporary(&output_path);

    remove_files([&input_path, &output_path]);
}

#[test]
fn cli_rejects_compact_manifest_over_configured_page_limit_before_image_io() {
    let manifest_path = temp_path("oversized-manifest").with_extension("tsv");
    let output_path = temp_path("oversized-manifest-output").with_extension("pdf");
    fs::write(
        &manifest_path,
        "image\t72\t72\t/missing-one.ppm\nimage\t72\t72\t/missing-two.ppm\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .env("EVB_PDF_COMBINE_MAX_PAGES", "1")
        .args([
            "--output",
            output_path.to_str().unwrap(),
            "--compact-manifest",
        ])
        .arg(&manifest_path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let envelope: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(envelope["code"], "too-large");
    assert!(envelope["message"]
        .as_str()
        .unwrap()
        .contains("1-page admission ceiling"));
    assert!(!output_path.exists());

    remove_files([&manifest_path, &output_path]);
}

#[test]
fn cli_rejects_oversized_jpeg_and_jp2_dimensions_before_pdf_output() {
    let fixtures = [
        ("jpg", oversized_jpeg(2_000, 2_000)),
        ("jp2", oversized_jp2(2_000, 2_000)),
    ];

    for (extension, bytes) in fixtures {
        let input_path = temp_path("oversized-dimensions").with_extension(extension);
        let output_path = temp_path("oversized-dimensions-output").with_extension("pdf");
        fs::write(&input_path, bytes).unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
            .env("EVB_PDF_COMBINE_MAX_IMAGE_PIXELS", "1000000")
            .args(["--output", output_path.to_str().unwrap(), "--"])
            .arg(&input_path)
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "{extension} unexpectedly succeeded"
        );
        let envelope: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(envelope["code"], "too-large", "{extension}: {envelope}");
        assert!(!output_path.exists());
        assert_no_sibling_temporary(&output_path);

        remove_files([&input_path, &output_path]);
    }
}

#[test]
fn cli_rejects_jpeg_with_header_but_no_decodable_scan() {
    let input_path = temp_path("fake-jpeg").with_extension("jpg");
    let output_path = temp_path("fake-jpeg-output").with_extension("pdf");
    fs::write(&input_path, oversized_jpeg(1, 1)).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .args(["--output", output_path.to_str().unwrap(), "--"])
        .arg(&input_path)
        .output()
        .unwrap();

    assert!(!output.status.success(), "fake JPEG unexpectedly succeeded");
    let envelope: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(envelope["code"], "native-failure");
    assert!(envelope["message"]
        .as_str()
        .unwrap()
        .contains("JPEG scan data is not decodable"));
    assert!(!output_path.exists());
    assert_no_sibling_temporary(&output_path);

    remove_files([&input_path, &output_path]);
}

#[test]
fn cli_rejects_jp2_with_header_but_no_codestream() {
    let input_path = temp_path("fake-jp2").with_extension("jp2");
    let output_path = temp_path("fake-jp2-output").with_extension("pdf");
    fs::write(&input_path, oversized_jp2(1, 1)).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .args(["--output", output_path.to_str().unwrap(), "--"])
        .arg(&input_path)
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "header-only JP2 unexpectedly succeeded"
    );
    let envelope: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(envelope["code"], "native-failure");
    assert!(envelope["message"]
        .as_str()
        .unwrap()
        .contains("JPEG 2000 payload is not decodable"));
    assert!(!output_path.exists());
    assert_no_sibling_temporary(&output_path);

    remove_files([&input_path, &output_path]);
}

#[test]
fn cli_accepts_decodable_jpeg_and_compatible_jp2() {
    for (label, extension, bytes) in [
        ("jpeg-gray", "jpg", valid_gray_jpeg()),
        ("jpeg-rgb", "jpg", valid_rgb_jpeg()),
        ("jp2-gray", "jp2", valid_gray_jp2()),
        ("jp2-rgb", "jp2", valid_rgb_jp2()),
    ] {
        let input_path = temp_path(label).with_extension(extension);
        let output_path = temp_path(&format!("{label}-output")).with_extension("pdf");
        fs::write(&input_path, bytes).unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
            .args(["--output", output_path.to_str().unwrap(), "--"])
            .arg(&input_path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{label}: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(fs::read(&output_path).unwrap().starts_with(b"%PDF-"));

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
fn cli_rejects_unsupported_cmyk_and_ycck_jpegs_at_metadata_admission() {
    for (label, bytes) in [
        ("cmyk-jpeg", valid_cmyk_jpeg()),
        ("ycck-jpeg", valid_ycck_jpeg()),
    ] {
        let input_path = temp_path(label).with_extension("jpg");
        let output_path = temp_path(&format!("{label}-output")).with_extension("pdf");
        fs::write(&input_path, bytes).unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
            .args(["--output", output_path.to_str().unwrap(), "--"])
            .arg(&input_path)
            .output()
            .unwrap();

        assert!(!output.status.success(), "{label} unexpectedly succeeded");
        let envelope: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(envelope["code"], "native-failure");
        assert_eq!(envelope["message"], "Unsupported JPEG component count: 4");
        assert!(!output_path.exists());
        assert_no_sibling_temporary(&output_path);

        remove_files([&input_path, &output_path]);
    }
}

#[test]
fn cli_rejects_truncated_mismatched_and_unsupported_image_inputs() {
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
        let output_path = temp_path("rejected-image-output").with_extension("pdf");
        fs::write(&input_path, bytes).unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
            .args(["--output", output_path.to_str().unwrap(), "--"])
            .arg(&input_path)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{label} unexpectedly succeeded");
        let envelope: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(envelope["code"], expected_code, "{label}: {envelope}");
        assert!(!output_path.exists());
        assert_no_sibling_temporary(&output_path);

        remove_files([&input_path, &output_path]);
    }
}

#[test]
fn cli_rejects_a_single_compact_manifest_record_above_the_byte_limit() {
    let manifest_path = temp_path("oversized-manifest-record").with_extension("tsv");
    let output_path = temp_path("oversized-manifest-bytes-output").with_extension("pdf");
    File::create(&manifest_path)
        .unwrap()
        .set_len((64 * 1024 * 1024) + 1)
        .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .args([
            "--output",
            output_path.to_str().unwrap(),
            "--compact-manifest",
        ])
        .arg(&manifest_path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let envelope: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(envelope["code"], "too-large");
    assert!(envelope["message"]
        .as_str()
        .unwrap()
        .contains("65536-byte admission ceiling"));
    assert!(!output_path.exists());

    remove_files([&manifest_path, &output_path]);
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

fn large_valid_jpeg() -> Vec<u8> {
    let mut pixels = Vec::with_capacity(1024 * 1024 * 3);
    for index in 0..(1024 * 1024) {
        let value = index as u32;
        pixels.extend_from_slice(&[
            (value.wrapping_mul(17) & 0xff) as u8,
            (value.wrapping_mul(31) & 0xff) as u8,
            (value.wrapping_mul(47) & 0xff) as u8,
        ]);
    }
    encode_jpeg_with_dimensions(&pixels, 1024, 1024, ColorType::Rgb)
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
fn cli_combines_over_300_inputs_under_tight_open_file_limit_and_preserves_order() {
    let dir = temp_path("large-batch-fd-cap");
    fs::create_dir_all(&dir).unwrap();

    const PAGE_COUNT: usize = 320;
    let mut input_paths = Vec::with_capacity(PAGE_COUNT);
    let mut inputs_file_contents = String::new();
    let mut jsonl_contents = format!(
        "{{\"format\":\"evb-pdf-image-combine-jsonl\",\"schemaVersion\":1,\"pageCount\":{PAGE_COUNT}}}\n"
    );
    for index in 0..PAGE_COUNT {
        let width = 1 + (index % 7);
        let mut ppm = format!("P6\n{width} 1\n255\n").into_bytes();
        for x in 0..width {
            ppm.extend_from_slice(&[(index & 0xff) as u8, (x * 29) as u8, 0x40]);
        }
        let path = dir.join(format!("page-{index:04}.ppm"));
        fs::write(&path, ppm).unwrap();
        inputs_file_contents.push_str(&format!("{}\n", path.display()));
        jsonl_contents.push_str(&format!("image\t72\t72\t{}\n", path.display()));
        input_paths.push(path);
    }

    let inputs_file = dir.join("inputs.txt");
    let jsonl_file = dir.join("manifest.jsonl");
    let pdf_from_inputs = dir.join("from-inputs.pdf");
    let pdf_from_jsonl = dir.join("from-jsonl.pdf");
    let tiff_output = dir.join("from-inputs.tiff");
    fs::write(&inputs_file, &inputs_file_contents).unwrap();
    fs::write(&jsonl_file, &jsonl_contents).unwrap();

    let run_with_fd_limit = |args: &[&str]| -> process::Output {
        let binary = env!("CARGO_BIN_EXE_evb-pdf-image-combine");
        #[cfg(unix)]
        let mut command = {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "ulimit -n 128 && exec \"$@\"", "sh", binary]);
            cmd.args(args);
            cmd
        };
        #[cfg(not(unix))]
        let mut command = {
            let mut cmd = Command::new(binary);
            cmd.args(args);
            cmd
        };
        command
            .env("EVB_PDF_COMBINE_MAX_PAGES", PAGE_COUNT.to_string())
            .env("EVB_PDF_COMBINE_THREADS", "4")
            .env("EVB_PDF_COMBINE_MAX_OPEN_FDS", "8")
            .output()
            .unwrap()
    };

    // 1. --inputs-file path with 320 inputs under RLIMIT_NOFILE=128.
    let output = run_with_fd_limit(&[
        "--output",
        pdf_from_inputs.to_str().unwrap(),
        "--inputs-file",
        inputs_file.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "320-input CLI combine failed under ulimit -n 128: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let pdf_bytes = fs::read(&pdf_from_inputs).unwrap();
    let pdf_text = String::from_utf8_lossy(&pdf_bytes);
    assert!(pdf_text.contains(&format!("/Count {PAGE_COUNT}")));
    let widths: Vec<usize> = pdf_text
        .match_indices("/Subtype /Image /Width ")
        .map(|(idx, marker)| {
            pdf_text[idx + marker.len()..]
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    assert_eq!(widths.len(), PAGE_COUNT);
    for (index, width) in widths.into_iter().enumerate() {
        assert_eq!(width, 1 + (index % 7), "page {index} out of order");
    }

    // 2. --compact-manifest JSONL path with 320 inputs under RLIMIT_NOFILE=128.
    let jsonl_output = run_with_fd_limit(&[
        "--output",
        pdf_from_jsonl.to_str().unwrap(),
        "--compact-manifest",
        jsonl_file.to_str().unwrap(),
    ]);
    assert!(
        jsonl_output.status.success(),
        "320-input JSONL CLI combine failed under ulimit -n 128: {}",
        String::from_utf8_lossy(&jsonl_output.stderr)
    );
    let jsonl_pdf_bytes = fs::read(&pdf_from_jsonl).unwrap();
    let jsonl_pdf_text = String::from_utf8_lossy(&jsonl_pdf_bytes);
    assert!(jsonl_pdf_text.contains(&format!("/Count {PAGE_COUNT}")));

    // 3. --format tiff with 320 inputs under RLIMIT_NOFILE=128.
    let tiff_result = run_with_fd_limit(&[
        "--format",
        "tiff",
        "--output",
        tiff_output.to_str().unwrap(),
        "--inputs-file",
        inputs_file.to_str().unwrap(),
    ]);
    assert!(
        tiff_result.status.success(),
        "320-input TIFF export failed under ulimit -n 128: {}",
        String::from_utf8_lossy(&tiff_result.stderr)
    );
    assert!(fs::metadata(&tiff_output).unwrap().len() > 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_rejects_same_file_and_hard_link_output_aliases_without_clobbering_input() {
    let dir = temp_path("alias-protection");
    fs::create_dir_all(&dir).unwrap();

    let first_input = dir.join("first.ppm");
    let second_input = dir.join("second.ppm");
    let hardlink_output = dir.join("hardlink.pdf");
    let first_bytes = b"P6\n1 1\n255\n\xaa\xbb\xcc";
    let second_bytes = b"P6\n2 1\n255\n\x11\x22\x33\x44\x55\x66";
    fs::write(&first_input, first_bytes).unwrap();
    fs::write(&second_input, second_bytes).unwrap();
    fs::hard_link(&second_input, &hardlink_output).unwrap();

    // Same-file alias on a later page under concurrent workers.
    let same_file = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .env("EVB_PDF_COMBINE_THREADS", "4")
        .args(["--output", second_input.to_str().unwrap(), "--"])
        .args([&first_input, &second_input])
        .output()
        .unwrap();
    assert!(!same_file.status.success());
    let envelope: serde_json::Value = serde_json::from_slice(&same_file.stderr).unwrap();
    assert_eq!(envelope["code"], "native-failure");
    assert!(
        envelope["message"]
            .as_str()
            .unwrap()
            .contains("Output aliases an input file"),
        "{envelope}"
    );
    assert_eq!(fs::read(&second_input).unwrap(), second_bytes);
    assert_no_sibling_temporary(&second_input);

    // Hard-link alias on a later page under concurrent workers.
    let hardlink = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .env("EVB_PDF_COMBINE_THREADS", "4")
        .args(["--output", hardlink_output.to_str().unwrap(), "--"])
        .args([&first_input, &second_input])
        .output()
        .unwrap();
    assert!(!hardlink.status.success());
    let envelope: serde_json::Value = serde_json::from_slice(&hardlink.stderr).unwrap();
    assert_eq!(envelope["code"], "native-failure");
    assert!(
        envelope["message"]
            .as_str()
            .unwrap()
            .contains("Output aliases an input file"),
        "{envelope}"
    );
    assert_eq!(fs::read(&second_input).unwrap(), second_bytes);
    assert_eq!(fs::read(&hardlink_output).unwrap(), second_bytes);
    assert_no_sibling_temporary(&hardlink_output);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn compact_manifest_streams_padded_single_frame_tiff_past_max_input_mb() {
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
        // Sparse-pad the TIFF past the 16 MiB `EVB_PDF_COMBINE_MAX_INPUT_MB`
        // whole-file ceiling while keeping the IFD and strip valid.
        file.set_len(17 * 1024 * 1024).unwrap();
    }

    let manifest_path = dir.join("manifest.tsv");
    let output_path = dir.join("output.pdf");
    fs::write(
        &manifest_path,
        format!("image\t72\t72\t{}\n", tiff_path.display()),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
        .env("EVB_PDF_COMBINE_MAX_INPUT_MB", "16")
        .env("EVB_PDF_COMBINE_THREADS", "2")
        .args([
            "--output",
            output_path.to_str().unwrap(),
            "--compact-manifest",
        ])
        .arg(&manifest_path)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "compact-manifest single-frame TIFF padded past EVB_PDF_COMBINE_MAX_INPUT_MB failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let pdf = fs::read(&output_path).unwrap();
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

    // Verify the CLI path emits matching PDF headers for .jp2, .jpg, and .png inputs.
    for (label, extension, bytes, expected_header) in [
        ("jp2-header", "jp2", jp2_bytes, b"%PDF-1.5\n".as_slice()),
        ("jpg-header", "jpg", jpeg_bytes, b"%PDF-1.4\n".as_slice()),
        ("png-header", "png", png_bytes, b"%PDF-1.4\n".as_slice()),
    ] {
        let input_path = temp_path(label).with_extension(extension);
        let output_path = temp_path(&format!("{label}-out")).with_extension("pdf");
        fs::write(&input_path, bytes).unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-image-combine"))
            .args(["--output", output_path.to_str().unwrap(), "--"])
            .arg(&input_path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{label} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let pdf = fs::read(&output_path).unwrap();
        assert!(
            pdf.starts_with(expected_header),
            "{label} expected header {:?}, got {:?}",
            String::from_utf8_lossy(expected_header),
            String::from_utf8_lossy(&pdf[..pdf.len().min(16)])
        );
        remove_files([&input_path, &output_path]);
    }
}

fn temp_path(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    env::temp_dir().join(format!(
        "evb-pdf-image-combine-{label}-{}-{nanos}",
        process::id()
    ))
}

fn assert_no_sibling_temporary(output_path: &Path) {
    let marker = format!(
        ".{}.evb-tmp-",
        output_path.file_name().unwrap().to_string_lossy()
    );
    let leftovers = fs::read_dir(output_path.parent().unwrap())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&marker))
        .count();
    assert_eq!(leftovers, 0);
}

fn remove_files<const N: usize>(paths: [&PathBuf; N]) {
    for path in paths {
        let _ = fs::remove_file(path);
    }
}
