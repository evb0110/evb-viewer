use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

fn temp_path(label: &str, extension: &str) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "evb-pdf-page-ops-ws09d-{label}-{}-{nonce}-{seq}.{extension}",
        std::process::id()
    ))
}

struct Cleanup(Vec<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Builds a valid classic-xref PDF from raw indirect object bodies so decimal
/// tokens can be placed verbatim without `f32` quantization.
fn build_raw_pdf(objects: &[(u32, &str)], root_id: u32) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let max_id = objects.iter().map(|(id, _)| *id).max().unwrap_or(0);
    let mut offsets = vec![None; (max_id + 1) as usize];
    for &(id, body) in objects {
        offsets[id as usize] = Some(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
    for slot in offsets.iter().skip(1) {
        match slot {
            Some(offset) => out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes()),
            None => out.extend_from_slice(b"0000000000 65535 f \n"),
        }
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            max_id + 1
        )
        .as_bytes(),
    );
    out
}

fn fraction_geometry_pdf_bytes() -> Vec<u8> {
    build_raw_pdf(
        &[
            (1, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>"),
            (
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [12345678.01 12345678.01 12345678.26 12345678.26] /Resources << /Font << /F1 8 0 R >> >> /Contents 5 0 R >>",
            ),
            (
                4,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 120] /Resources << /Font << /F1 8 0 R >> >> /Contents 6 0 R >>",
            ),
            (
                5,
                "<< /Length 36 >>\nstream\nBT /F1 11 Tf 10 20 Td (FIRST) Tj ET\n\nendstream",
            ),
            (
                6,
                "<< /Length 37 >>\nstream\nBT /F1 11 Tf 10 20 Td (SECOND) Tj ET\n\nendstream",
            ),
            (8, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        ],
        1,
    )
}

fn integer_precision_pdf_bytes() -> Vec<u8> {
    build_raw_pdf(
        &[
            (1, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>"),
            (
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [12345678 12345678 12345679 12345679] /Resources << /Font << /F1 8 0 R >> >> /Contents 5 0 R >>",
            ),
            (
                4,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 120] /Resources << /Font << /F1 8 0 R >> >> /Contents 6 0 R >>",
            ),
            (
                5,
                "<< /Length 36 >>\nstream\nBT /F1 11 Tf 10 20 Td (FIRST) Tj ET\n\nendstream",
            ),
            (
                6,
                "<< /Length 37 >>\nstream\nBT /F1 11 Tf 10 20 Td (SECOND) Tj ET\n\nendstream",
            ),
            (8, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        ],
        1,
    )
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(args)
        .output()
        .unwrap()
}

fn run_page_geometry_raw(input: &Path, page: u32) -> (String, Value) {
    let page_s = page.to_string();
    let out = run_cli(&[
        "page-geometry",
        "--input",
        input.to_str().unwrap(),
        "--page",
        &page_s,
    ]);
    assert!(
        out.status.success(),
        "page-geometry failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8(out.stdout).unwrap();
    let value = serde_json::from_str(&raw).unwrap();
    (raw, value)
}

fn run_page_geometry(input: &Path, page: u32) -> Value {
    run_page_geometry_raw(input, page).1
}

fn run_page_sizes(input: &Path, metadata_only: bool) -> Vec<Value> {
    let output_path = temp_path("sizes", "jsonl");
    let _cleanup = Cleanup(vec![output_path.clone()]);
    let mut args = vec![
        "page-sizes",
        "--input",
        input.to_str().unwrap(),
        "--output",
        output_path.to_str().unwrap(),
    ];
    if metadata_only {
        args.push("--metadata-only");
    }
    let out = run_cli(&args);
    assert!(
        out.status.success(),
        "page-sizes failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = fs::read_to_string(&output_path).unwrap();
    let mut pages = Vec::new();
    for line in text.lines().skip(1) {
        let chunk: Value = serde_json::from_str(line).unwrap();
        if let Some(items) = chunk["pages"].as_array() {
            pages.extend(items.iter().cloned());
        }
    }
    pages
}

fn assert_qpdf_valid(path: &Path) {
    let Ok(output) = Command::new("qpdf").args(["--check"]).arg(path).output() else {
        return;
    };
    assert!(
        output.status.success(),
        "qpdf --check failed for {}: {}\n{}",
        path.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn fraction_and_integer_precision_fixtures_round_trip_exact_f64_across_all_operations() {
    let frac_in = temp_path("fraction-in", "pdf");
    let frac_crop = temp_path("fraction-crop", "pdf");
    let frac_uncrop = temp_path("fraction-uncrop", "pdf");
    let frac_split = temp_path("fraction-split", "pdf");
    let frac_extract = temp_path("fraction-extract", "pdf");
    let int_in = temp_path("integer-in", "pdf");
    let int_crop = temp_path("integer-crop", "pdf");
    let int_uncrop = temp_path("integer-uncrop", "pdf");
    let int_split = temp_path("integer-split", "pdf");
    let int_extract = temp_path("integer-extract", "pdf");
    let pages_file = temp_path("pages", "txt");
    let split_frac_json = temp_path("split-frac", "json");
    let split_int_json = temp_path("split-int", "json");
    let _cleanup = Cleanup(vec![
        frac_in.clone(),
        frac_crop.clone(),
        frac_uncrop.clone(),
        frac_split.clone(),
        frac_extract.clone(),
        int_in.clone(),
        int_crop.clone(),
        int_uncrop.clone(),
        int_split.clone(),
        int_extract.clone(),
        pages_file.clone(),
        split_frac_json.clone(),
        split_int_json.clone(),
    ]);

    fs::write(&frac_in, fraction_geometry_pdf_bytes()).unwrap();
    fs::write(&int_in, integer_precision_pdf_bytes()).unwrap();
    fs::write(&pages_file, b"1\n").unwrap();

    // 1. Read geometry & sizes (both metadata-only and full) on fraction-geometry.
    let g = run_page_geometry(&frac_in, 1);
    assert_eq!(g["mediaBox"]["x"], 12345678.01);
    assert_eq!(g["mediaBox"]["y"], 12345678.01);
    assert_eq!(g["mediaBox"]["width"], 12345678.26_f64 - 12345678.01_f64);
    assert_eq!(g["mediaBox"]["height"], 12345678.26_f64 - 12345678.01_f64);
    assert!(g["cropBox"].is_null());

    for metadata_only in [true, false] {
        let sizes = run_page_sizes(&frac_in, metadata_only);
        assert_eq!(sizes[0]["xPoints"], 12345678.01);
        assert_eq!(sizes[0]["yPoints"], 12345678.01);
        assert_eq!(sizes[0]["widthPoints"], 12345678.26_f64 - 12345678.01_f64);
        assert_eq!(sizes[0]["heightPoints"], 12345678.26_f64 - 12345678.01_f64);
    }

    // 2. Subunit crop + remove-crop on fraction-geometry.
    let crop_out = run_cli(&[
        "crop",
        "--input",
        frac_in.to_str().unwrap(),
        "--output",
        frac_crop.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
        "--top",
        "0.05",
        "--bottom",
        "0.04",
        "--left",
        "0.02",
        "--right",
        "0.03",
    ]);
    assert!(
        crop_out.status.success(),
        "fraction crop failed: {}",
        String::from_utf8_lossy(&crop_out.stderr)
    );
    assert_qpdf_valid(&frac_crop);

    let expected_x1 = 12345678.01_f64 + 0.02_f64;
    let expected_y1 = 12345678.01_f64 + 0.04_f64;
    let expected_x2 = 12345678.26_f64 - 0.03_f64;
    let expected_y2 = 12345678.26_f64 - 0.05_f64;
    let (cropped_json, cropped_g) = run_page_geometry_raw(&frac_crop, 1);
    assert_eq!(cropped_g["mediaBox"]["x"], 12345678.01);
    assert_eq!(cropped_g["cropBox"]["x"], expected_x1);
    // Verify exact serialized JSON f64 tokens (serde_json without `float_roundtrip`
    // can differ by 1 ULP on 17-digit decimals when re-parsing JSON into Value).
    assert!(
        cropped_json.contains(&format!("\"y\":{expected_y1}")),
        "expected exact y={expected_y1} in {cropped_json}"
    );
    assert!(
        cropped_json.contains(&format!("\"width\":{}", expected_x2 - expected_x1)),
        "expected exact width={} in {cropped_json}",
        expected_x2 - expected_x1
    );
    assert!(
        cropped_json.contains(&format!("\"height\":{}", expected_y2 - expected_y1)),
        "expected exact height={} in {cropped_json}",
        expected_y2 - expected_y1
    );

    let cropped_text = String::from_utf8_lossy(&fs::read(&frac_crop).unwrap()).into_owned();
    assert!(cropped_text.contains(&expected_x1.to_string()));
    assert!(cropped_text.contains(&expected_y1.to_string()));
    assert!(cropped_text.contains(&expected_x2.to_string()));
    assert!(cropped_text.contains(&expected_y2.to_string()));
    // Untouched MediaBox in the appended page dictionary keeps exact source tokens.
    assert!(
        cropped_text.matches("12345678.01").count() >= 4,
        "MediaBox must keep exact tokens in appended revision"
    );

    let uncrop_out = run_cli(&[
        "remove-crop",
        "--input",
        frac_crop.to_str().unwrap(),
        "--output",
        frac_uncrop.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
    ]);
    assert!(
        uncrop_out.status.success(),
        "fraction remove-crop failed: {}",
        String::from_utf8_lossy(&uncrop_out.stderr)
    );
    assert_qpdf_valid(&frac_uncrop);
    let restored_g = run_page_geometry(&frac_uncrop, 1);
    assert_eq!(restored_g["mediaBox"]["x"], 12345678.01);
    assert_eq!(
        restored_g["mediaBox"]["width"],
        12345678.26_f64 - 12345678.01_f64
    );
    assert!(restored_g["cropBox"].is_null());

    // 3. Split-pages on fraction-geometry with exact f64 box.
    fs::write(
        &split_frac_json,
        serde_json::to_vec(&json!({
            "pages": [{
                "sourcePageIndex": 0,
                "rotationQuarterTurns": 0,
                "outputs": [{
                    "cropRect": {
                        "x": 12345678.01_f64,
                        "y": 12345678.01_f64,
                        "width": 0.25_f64,
                        "height": 0.25_f64
                    }
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let split_out = run_cli(&[
        "split-pages",
        "--input",
        frac_in.to_str().unwrap(),
        "--output",
        frac_split.to_str().unwrap(),
        "--instructions-file",
        split_frac_json.to_str().unwrap(),
    ]);
    assert!(
        split_out.status.success(),
        "fraction split-pages failed: {}",
        String::from_utf8_lossy(&split_out.stderr)
    );
    assert_qpdf_valid(&frac_split);
    let split_g = run_page_geometry(&frac_split, 1);
    assert_eq!(split_g["mediaBox"]["x"], 12345678.01);
    assert_eq!(split_g["mediaBox"]["y"], 12345678.01);
    assert_eq!(split_g["mediaBox"]["width"], 0.25);
    assert_eq!(split_g["mediaBox"]["height"], 0.25);

    // 4. Extract-pages on fraction-geometry keeps exact tokens to the last digit.
    let extract_out = run_cli(&[
        "extract-pages",
        "--input",
        frac_in.to_str().unwrap(),
        "--output",
        frac_extract.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
    ]);
    assert!(
        extract_out.status.success(),
        "fraction extract-pages failed: {}",
        String::from_utf8_lossy(&extract_out.stderr)
    );
    assert_qpdf_valid(&frac_extract);
    let extract_text = String::from_utf8_lossy(&fs::read(&frac_extract).unwrap()).into_owned();
    assert!(extract_text.contains("[12345678.01 12345678.01 12345678.26 12345678.26]"));
    let extract_g = run_page_geometry(&frac_extract, 1);
    assert_eq!(extract_g["mediaBox"]["x"], 12345678.01);
    assert_eq!(
        extract_g["mediaBox"]["width"],
        12345678.26_f64 - 12345678.01_f64
    );

    // 5. Same full pipeline on integer geometry-precision fixture.
    let ig = run_page_geometry(&int_in, 1);
    assert_eq!(ig["mediaBox"]["x"], 12345678.0);
    assert_eq!(ig["mediaBox"]["width"], 1.0);
    assert_eq!(run_page_sizes(&int_in, true)[0]["widthPoints"], 1.0);
    assert_eq!(run_page_sizes(&int_in, false)[0]["widthPoints"], 1.0);

    let int_crop_out = run_cli(&[
        "crop",
        "--input",
        int_in.to_str().unwrap(),
        "--output",
        int_crop.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
        "--top",
        "0.25",
        "--bottom",
        "0.25",
        "--left",
        "0.25",
        "--right",
        "0.25",
    ]);
    assert!(
        int_crop_out.status.success(),
        "{}",
        String::from_utf8_lossy(&int_crop_out.stderr)
    );
    assert_qpdf_valid(&int_crop);
    let int_cropped_g = run_page_geometry(&int_crop, 1);
    assert_eq!(int_cropped_g["cropBox"]["x"], 12345678.25);
    assert_eq!(int_cropped_g["cropBox"]["width"], 0.5);

    let int_uncrop_out = run_cli(&[
        "remove-crop",
        "--input",
        int_crop.to_str().unwrap(),
        "--output",
        int_uncrop.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
    ]);
    assert!(int_uncrop_out.status.success());
    assert_qpdf_valid(&int_uncrop);
    assert!(run_page_geometry(&int_uncrop, 1)["cropBox"].is_null());

    fs::write(
        &split_int_json,
        serde_json::to_vec(&json!({
            "pages": [{
                "sourcePageIndex": 0,
                "rotationQuarterTurns": 0,
                "outputs": [{
                    "cropRect": {
                        "x": 12345678.0_f64,
                        "y": 12345678.0_f64,
                        "width": 1.0_f64,
                        "height": 1.0_f64
                    }
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(run_cli(&[
        "split-pages",
        "--input",
        int_in.to_str().unwrap(),
        "--output",
        int_split.to_str().unwrap(),
        "--instructions-file",
        split_int_json.to_str().unwrap(),
    ])
    .status
    .success());
    assert_qpdf_valid(&int_split);
    assert_eq!(run_page_geometry(&int_split, 1)["mediaBox"]["width"], 1.0);

    assert!(run_cli(&[
        "extract-pages",
        "--input",
        int_in.to_str().unwrap(),
        "--output",
        int_extract.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
    ])
    .status
    .success());
    assert_qpdf_valid(&int_extract);
    assert_eq!(run_page_geometry(&int_extract, 1)["mediaBox"]["width"], 1.0);
}

#[test]
fn inherited_indirect_and_scalar_indirect_boxes_and_tiny_fractions_stay_exact() {
    let inherited_pdf = temp_path("inherited-box", "pdf");
    let indirect_arr_pdf = temp_path("indirect-array-box", "pdf");
    let indirect_scalar_pdf = temp_path("indirect-scalar-box", "pdf");
    let tiny_pdf = temp_path("tiny-fraction", "pdf");
    let tiny_cropped = temp_path("tiny-cropped", "pdf");
    let indirect_uncrop = temp_path("indirect-uncrop", "pdf");
    let inherited_extract = temp_path("inherited-extract", "pdf");
    let pages_file = temp_path("p1", "txt");
    let _cleanup = Cleanup(vec![
        inherited_pdf.clone(),
        indirect_arr_pdf.clone(),
        indirect_scalar_pdf.clone(),
        tiny_pdf.clone(),
        tiny_cropped.clone(),
        indirect_uncrop.clone(),
        inherited_extract.clone(),
        pages_file.clone(),
    ]);
    fs::write(&pages_file, b"1\n").unwrap();

    // 1. Inherited direct MediaBox on /Pages + fractional /Rotate 90.0000001 (must read as 0!).
    fs::write(
        &inherited_pdf,
        build_raw_pdf(
            &[
                (1, "<< /Type /Catalog /Pages 2 0 R >>"),
                (
                    2,
                    "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [12345678.01 12345678.01 12345678.26 12345678.26] /Rotate 90.0000001 >>",
                ),
                (3, "<< /Type /Page /Parent 2 0 R /Resources << >> >>"),
            ],
            1,
        ),
    )
    .unwrap();
    let g_inh = run_page_geometry(&inherited_pdf, 1);
    assert_eq!(g_inh["mediaBox"]["x"], 12345678.01);
    assert_eq!(
        g_inh["mediaBox"]["width"],
        12345678.26_f64 - 12345678.01_f64
    );
    assert_eq!(
        g_inh["rotation"], 0,
        "fractional /Rotate 90.0000001 rounded to 90 by f32 must still read as 0"
    );

    assert!(run_cli(&[
        "extract-pages",
        "--input",
        inherited_pdf.to_str().unwrap(),
        "--output",
        inherited_extract.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
    ])
    .status
    .success());
    assert_qpdf_valid(&inherited_extract);
    let ext_g = run_page_geometry(&inherited_extract, 1);
    assert_eq!(ext_g["mediaBox"]["x"], 12345678.01);
    assert_eq!(
        ext_g["mediaBox"]["width"],
        12345678.26_f64 - 12345678.01_f64
    );

    // 2. Indirect MediaBox array 4 0 R + exact remove-crop keeps reference.
    fs::write(
        &indirect_arr_pdf,
        build_raw_pdf(
            &[
                (1, "<< /Type /Catalog /Pages 2 0 R >>"),
                (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                (
                    3,
                    "<< /Type /Page /Parent 2 0 R /MediaBox 4 0 R /Resources << >> >>",
                ),
                (4, "[12345678.01 12345678.01 12345678.26 12345678.26]"),
            ],
            1,
        ),
    )
    .unwrap();
    let g_arr = run_page_geometry(&indirect_arr_pdf, 1);
    assert_eq!(g_arr["mediaBox"]["x"], 12345678.01);
    assert_eq!(
        g_arr["mediaBox"]["width"],
        12345678.26_f64 - 12345678.01_f64
    );
    assert!(run_cli(&[
        "remove-crop",
        "--input",
        indirect_arr_pdf.to_str().unwrap(),
        "--output",
        indirect_uncrop.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
    ])
    .status
    .success());
    assert_qpdf_valid(&indirect_uncrop);
    let uncrop_text = String::from_utf8_lossy(&fs::read(&indirect_uncrop).unwrap()).into_owned();
    assert!(
        uncrop_text.contains("/CropBox 4 0 R"),
        "restored CropBox should preserve indirect MediaBox reference"
    );

    // 3. Direct MediaBox with indirect scalar coordinates.
    fs::write(
        &indirect_scalar_pdf,
        build_raw_pdf(
            &[
                (1, "<< /Type /Catalog /Pages 2 0 R >>"),
                (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                (
                    3,
                    "<< /Type /Page /Parent 2 0 R /MediaBox [4 0 R 5 0 R 6 0 R 7 0 R] /Resources << >> >>",
                ),
                (4, "12345678.01"),
                (5, "12345678.02"),
                (6, "12345678.26"),
                (7, "12345678.52"),
            ],
            1,
        ),
    )
    .unwrap();
    let g_sc = run_page_geometry(&indirect_scalar_pdf, 1);
    assert_eq!(g_sc["mediaBox"]["x"], 12345678.01);
    assert_eq!(g_sc["mediaBox"]["y"], 12345678.02);
    assert_eq!(g_sc["mediaBox"]["width"], 12345678.26_f64 - 12345678.01_f64);
    assert_eq!(
        g_sc["mediaBox"]["height"],
        12345678.52_f64 - 12345678.02_f64
    );

    // 4. Ordinary 0.1 reads as exact f64 0.1 AND tiny fractional crop (0.0000005) does not round to 0 or emit scientific notation.
    fs::write(
        &tiny_pdf,
        build_raw_pdf(
            &[
                (1, "<< /Type /Catalog /Pages 2 0 R >>"),
                (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                (
                    3,
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100.1 200.2] /Resources << >> >>",
                ),
            ],
            1,
        ),
    )
    .unwrap();
    let g_tiny = run_page_geometry(&tiny_pdf, 1);
    assert_eq!(g_tiny["mediaBox"]["width"], 100.1_f64);
    assert_eq!(g_tiny["mediaBox"]["height"], 200.2_f64);

    let tiny_crop_out = run_cli(&[
        "crop",
        "--input",
        tiny_pdf.to_str().unwrap(),
        "--output",
        tiny_cropped.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
        "--top",
        "0",
        "--bottom",
        "0.00000025",
        "--left",
        "0.0000005",
        "--right",
        "0",
    ]);
    assert!(
        tiny_crop_out.status.success(),
        "{}",
        String::from_utf8_lossy(&tiny_crop_out.stderr)
    );
    assert_qpdf_valid(&tiny_cropped);
    let tiny_text = String::from_utf8_lossy(&fs::read(&tiny_cropped).unwrap()).into_owned();
    assert!(tiny_text.contains("0.0000005"));
    assert!(tiny_text.contains("0.00000025"));
    assert!(!tiny_text.contains("e-") && !tiny_text.contains("E-"));
    let tiny_after = run_page_geometry(&tiny_cropped, 1);
    assert_eq!(tiny_after["cropBox"]["x"], 0.0000005_f64);
    assert_eq!(tiny_after["cropBox"]["y"], 0.00000025_f64);
}

#[test]
fn f64_collapsed_extreme_box_is_refused_rather_than_becoming_us_letter() {
    let extreme = temp_path("f64-collapsed", "pdf");
    let _cleanup = Cleanup(vec![extreme.clone()]);
    fs::write(
        &extreme,
        build_raw_pdf(
            &[
                (1, "<< /Type /Catalog /Pages 2 0 R >>"),
                (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                (
                    3,
                    "<< /Type /Page /Parent 2 0 R /MediaBox [100000000000000000.01 0 100000000000000000.02 100] /Resources << >> >>",
                ),
            ],
            1,
        ),
    )
    .unwrap();
    let out = run_cli(&[
        "page-geometry",
        "--input",
        extreme.to_str().unwrap(),
        "--page",
        "1",
    ]);
    assert!(
        !out.status.success(),
        "f64-collapsed box must fail rather than fall back to US Letter: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}
