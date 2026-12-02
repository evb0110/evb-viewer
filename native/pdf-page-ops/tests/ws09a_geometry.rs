use lopdf::{content::Content, dictionary, Document, Object, Stream};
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
        "evb-pdf-page-ops-ws09a-{label}-{}-{nonce}-{seq}.{extension}",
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

fn write_two_page_pdf(path: &Path, page1_media_box: [Object; 4], page1_rotate: Option<Object>) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let content1_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 11 Tf 10 20 Td (FIRST) Tj ET".to_vec(),
    ));
    let content2_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 11 Tf 10 20 Td (SECOND) Tj ET".to_vec(),
    ));
    let mut page1 = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => page1_media_box.to_vec(),
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content1_id,
    };
    if let Some(rotate) = page1_rotate {
        page1.set("Rotate", rotate);
    }
    let page1_id = doc.add_object(page1);
    let page2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 120.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content2_id,
    });
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page1_id), Object::Reference(page2_id)],
            "Count" => 2,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    fs::write(path, bytes).unwrap();
}

fn run_page_geometry(input: &Path, page: u32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["page-geometry", "--input"])
        .arg(input)
        .args(["--page", &page.to_string()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "page-geometry failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn run_page_sizes(input: &Path, metadata_only: bool) -> Vec<Value> {
    let output_path = temp_path("sizes", "jsonl");
    let _cleanup = Cleanup(vec![output_path.clone()]);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"));
    cmd.args(["page-sizes", "--input"])
        .arg(input)
        .arg("--output")
        .arg(&output_path);
    if metadata_only {
        cmd.arg("--metadata-only");
    }
    let result = cmd.output().unwrap();
    assert!(
        result.status.success(),
        "page-sizes failed: {}",
        String::from_utf8_lossy(&result.stderr)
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

fn run_split_pages(input: &Path, output: &Path, instructions: &Value) -> Output {
    let instructions_path = temp_path("split-instructions", "json");
    let _cleanup = Cleanup(vec![instructions_path.clone()]);
    fs::write(
        &instructions_path,
        serde_json::to_vec(instructions).unwrap(),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["split-pages", "--input"])
        .arg(input)
        .arg("--instructions-file")
        .arg(&instructions_path)
        .arg("--output")
        .arg(output)
        .output()
        .unwrap()
}

fn run_extract_pages(input: &Path, output: &Path, pages: &str) -> Output {
    let pages_file = temp_path("extract-pages", "txt");
    let _cleanup = Cleanup(vec![pages_file.clone()]);
    fs::write(&pages_file, pages).unwrap();
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["extract-pages", "--input"])
        .arg(input)
        .arg("--pages-file")
        .arg(&pages_file)
        .arg("--output")
        .arg(output)
        .output()
        .unwrap()
}

fn run_print_layout(input: &Path, output: &Path, view_mode: &str, orientation: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args([
            "print-layout",
            "--input",
            input.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--view-mode",
            view_mode,
            "--orientation",
            orientation,
        ])
        .output()
        .unwrap()
}

#[test]
fn real_rotate_passes_geometry_sizes_split_and_extract() {
    let input = temp_path("rotate-real", "pdf");
    let split_out = temp_path("rotate-real-split", "pdf");
    let extract_out = temp_path("rotate-real-extract", "pdf");
    let _cleanup = Cleanup(vec![input.clone(), split_out.clone(), extract_out.clone()]);

    write_two_page_pdf(
        &input,
        [0.into(), 0.into(), 200.into(), 100.into()],
        Some(Object::Real(90.0)),
    );

    let geometry = run_page_geometry(&input, 1);
    assert_eq!(geometry["rotation"], 90);
    assert_eq!(geometry["mediaBox"]["width"], 200.0);
    assert_eq!(geometry["mediaBox"]["height"], 100.0);

    for metadata_only in [false, true] {
        let sizes = run_page_sizes(&input, metadata_only);
        assert_eq!(sizes.len(), 2);
        assert_eq!(sizes[0]["rotation"], 90);
        assert_eq!(sizes[0]["widthPoints"], 200.0);
        assert_eq!(sizes[0]["heightPoints"], 100.0);
        assert_eq!(sizes[1]["rotation"], 0);
        assert_eq!(sizes[1]["widthPoints"], 300.0);
        assert_eq!(sizes[1]["heightPoints"], 120.0);
    }

    let split_result = run_split_pages(
        &input,
        &split_out,
        &json!({
            "pages": [{
                "sourcePageIndex": 0,
                "rotationQuarterTurns": 0,
                "outputs": [{
                    "cropRect": { "x": 0, "y": 0, "width": 200, "height": 100 }
                }]
            }]
        }),
    );
    assert!(
        split_result.status.success(),
        "split-pages failed: {}",
        String::from_utf8_lossy(&split_result.stderr)
    );
    let split_doc = Document::load(&split_out).unwrap();
    let split_page_id = split_doc.get_pages()[&1];
    assert_eq!(
        split_doc
            .get_dictionary(split_page_id)
            .unwrap()
            .get(b"Rotate")
            .unwrap()
            .as_i64()
            .unwrap(),
        90
    );

    let extract_result = run_extract_pages(&input, &extract_out, "1\n");
    assert!(
        extract_result.status.success(),
        "extract-pages failed: {}",
        String::from_utf8_lossy(&extract_result.stderr)
    );
    let extracted_geometry = run_page_geometry(&extract_out, 1);
    assert_eq!(extracted_geometry["rotation"], 90);
}

#[test]
fn non_quarter_turn_and_signed_rotations_match_reference_readers_and_compose_upright() {
    let cases = [
        ("odd-45", Object::Integer(45), 0),
        ("neg-90", Object::Integer(-90), 270),
        ("large-450", Object::Integer(450), 90),
        ("real-90-5", Object::Real(90.5), 0),
        ("real-neg-90", Object::Real(-90.0), 270),
        ("real-450", Object::Real(450.0), 90),
    ];

    for (label, rotate, expected_rot) in cases {
        let input = temp_path(label, "pdf");
        let _cleanup = Cleanup(vec![input.clone()]);
        write_two_page_pdf(
            &input,
            [0.into(), 0.into(), 200.into(), 100.into()],
            Some(rotate),
        );

        let geometry = run_page_geometry(&input, 1);
        assert_eq!(geometry["rotation"], expected_rot, "case {label}");

        let sizes = run_page_sizes(&input, false);
        assert_eq!(sizes[0]["rotation"], expected_rot, "case {label}");
        assert_eq!(sizes[0]["widthPoints"], 200.0, "case {label}");
        assert_eq!(sizes[0]["heightPoints"], 100.0, "case {label}");
    }

    // Offset negative MediaBox with /Rotate 45 (bad-rotate.pdf shape) + print-layout upright check.
    let bad_rotate = temp_path("bad-rotate", "pdf");
    let split_out = temp_path("bad-rotate-split", "pdf");
    let print_out = temp_path("bad-rotate-print", "pdf");
    let _cleanup = Cleanup(vec![
        bad_rotate.clone(),
        split_out.clone(),
        print_out.clone(),
    ]);
    write_two_page_pdf(
        &bad_rotate,
        [(-30).into(), (-20).into(), 170.into(), 80.into()],
        Some(Object::Integer(45)),
    );

    assert_eq!(run_page_geometry(&bad_rotate, 1)["rotation"], 0);
    let sizes = run_page_sizes(&bad_rotate, false);
    assert_eq!(sizes[0]["rotation"], 0);
    assert_eq!(sizes[0]["widthPoints"], 200.0);
    assert_eq!(sizes[0]["heightPoints"], 100.0);

    let split_result = run_split_pages(
        &bad_rotate,
        &split_out,
        &json!({
            "pages": [{
                "sourcePageIndex": 0,
                "rotationQuarterTurns": 0,
                "outputs": [{
                    "cropRect": { "x": -30, "y": -20, "width": 200, "height": 100 }
                }]
            }]
        }),
    );
    assert!(
        split_result.status.success(),
        "split-pages failed: {}",
        String::from_utf8_lossy(&split_result.stderr)
    );
    let split_doc = Document::load(&split_out).unwrap();
    assert_eq!(
        split_doc
            .get_dictionary(split_doc.get_pages()[&1])
            .unwrap()
            .get(b"Rotate")
            .unwrap()
            .as_i64()
            .unwrap(),
        0
    );

    let print_result = run_print_layout(&bad_rotate, &print_out, "single", "portrait");
    assert!(
        print_result.status.success(),
        "print-layout failed: {}",
        String::from_utf8_lossy(&print_result.stderr)
    );
    let printed = Document::load(&print_out).unwrap();
    let sheet1 = printed.get_pages()[&1];
    let ops = Content::decode(&printed.get_page_content(sheet1))
        .unwrap()
        .operations;
    let cm = ops
        .iter()
        .find(|op| op.operator == "cm")
        .expect("composed sheet must contain a cm placement matrix");
    let to_f64 = |obj: &Object| match obj {
        Object::Integer(v) => *v as f64,
        Object::Real(v) => f64::from(*v),
        other => panic!("unexpected cm operand {other:?}"),
    };
    let a = to_f64(&cm.operands[0]);
    let b = to_f64(&cm.operands[1]);
    let c = to_f64(&cm.operands[2]);
    let d = to_f64(&cm.operands[3]);
    assert!(
        a > 0.0 && b == 0.0 && c == 0.0 && d > 0.0,
        "expected upright placement matrix, got [{a}, {b}, {c}, {d}]"
    );
}

#[test]
fn large_integer_media_box_reads_exactly_through_cli() {
    let input = temp_path("large-int-box", "pdf");
    let _cleanup = Cleanup(vec![input.clone()]);
    let base: i64 = 1_000_000_000_000;
    write_two_page_pdf(
        &input,
        [
            Object::Integer(base),
            Object::Integer(base),
            Object::Integer(base + 1),
            Object::Integer(base + 1),
        ],
        None,
    );

    let geometry = run_page_geometry(&input, 1);
    assert_eq!(geometry["mediaBox"]["x"], base as f64);
    assert_eq!(geometry["mediaBox"]["y"], base as f64);
    assert_eq!(geometry["mediaBox"]["width"], 1.0);
    assert_eq!(geometry["mediaBox"]["height"], 1.0);

    let sizes = run_page_sizes(&input, true);
    assert_eq!(sizes[0]["xPoints"], base as f64);
    assert_eq!(sizes[0]["yPoints"], base as f64);
    assert_eq!(sizes[0]["widthPoints"], 1.0);
    assert_eq!(sizes[0]["heightPoints"], 1.0);
}
