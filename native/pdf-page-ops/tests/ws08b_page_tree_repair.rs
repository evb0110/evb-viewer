#[path = "../../test-support/external_tool.rs"]
mod external_tool;

use lopdf::Document;
use serde_json::Value;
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
        "evb-pdf-page-ops-ws08b-{label}-{}-{nonce}-{seq}.{extension}",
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

fn build_classic_pdf(objects: &[(u32, u16, &str)], root_id: u32, free_ids: &[u32]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n%\xf0\xf1\xf2\xf3\n".to_vec();
    let max_num = objects
        .iter()
        .map(|(n, _, _)| *n)
        .chain(free_ids.iter().copied())
        .max()
        .unwrap_or(0);
    let mut entries: Vec<Option<(usize, u16)>> = vec![None; (max_num + 1) as usize];
    for &(num, gen, body) in objects {
        let offset = pdf.len();
        pdf.extend_from_slice(format!("{num} {gen} obj\n{body}\nendobj\n").as_bytes());
        entries[num as usize] = Some((offset, gen));
    }
    let xref_offset = pdf.len();
    let size = max_num + 1;
    pdf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for num in 1..size {
        if free_ids.contains(&num) {
            pdf.extend_from_slice(b"0000000000 00001 f \n");
        } else if let Some((offset, gen)) = entries[num as usize] {
            pdf.extend_from_slice(format!("{offset:010} {gen:05} n \n").as_bytes());
        } else {
            pdf.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {size} /Root {root_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

fn build_xref_stream_pdf_with_compressed_page(
    pages_body: &str,
    compressed_page_body: &str,
    extra_objects: &[(u32, &str)],
) -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n%\xf0\xf1\xf2\xf3\n".to_vec();
    let mut offsets: Vec<(u32, usize)> = Vec::new();

    let o1 = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets.push((1, o1));

    let o2 = pdf.len();
    pdf.extend_from_slice(format!("2 0 obj\n{pages_body}\nendobj\n").as_bytes());
    offsets.push((2, o2));

    let o4 = pdf.len();
    pdf.extend_from_slice(
        b"4 0 obj\n<< /Length 25 >>\nstream\n0 0 0 rg 10 10 30 40 re f\nendstream\nendobj\n",
    );
    offsets.push((4, o4));

    let header = b"3 0 ";
    let mut objstm_data = Vec::new();
    objstm_data.extend_from_slice(header);
    objstm_data.extend_from_slice(compressed_page_body.as_bytes());
    let o5 = pdf.len();
    pdf.extend_from_slice(
        format!(
            "5 0 obj\n<< /Length {} /Type /ObjStm /First {} /N 1 >>\nstream\n",
            objstm_data.len(),
            header.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&objstm_data);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    offsets.push((5, o5));

    for &(num, body) in extra_objects {
        let off = pdf.len();
        pdf.extend_from_slice(format!("{num} 0 obj\n{body}\nendobj\n").as_bytes());
        offsets.push((num, off));
    }

    let max_existing = offsets.iter().map(|(n, _)| *n).max().unwrap_or(5);
    let xref_num = max_existing + 1;
    let size = xref_num + 1;
    let xref_offset = pdf.len();
    offsets.push((xref_num, xref_offset));

    let mut rows = Vec::new();
    for num in 0..size {
        let (kind, f2, f3): (u8, u32, u16) = if num == 0 {
            (0, 0, 65535)
        } else if num == 3 {
            (2, 5, 0)
        } else if let Some(&(_, off)) = offsets.iter().find(|&&(n, _)| n == num) {
            (1, off as u32, 0)
        } else {
            (0, 0, 0)
        };
        rows.push(kind);
        rows.extend_from_slice(&f2.to_be_bytes());
        rows.extend_from_slice(&f3.to_be_bytes());
    }

    pdf.extend_from_slice(
        format!(
            "{xref_num} 0 obj\n<< /Length {} /Type /XRef /Size {size} /Root 1 0 R /W [1 4 2] >>\nstream\n",
            rows.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&rows);
    pdf.extend_from_slice(
        format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
    );
    pdf
}

fn run_append_admission(input: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["append-admission", "--input"])
        .arg(input)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "append-admission failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn run_repair_page_tree(input: &Path, output: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["repair-page-tree", "--input"])
        .arg(input)
        .args(["--output"])
        .arg(output)
        .output()
        .unwrap()
}

fn run_page_sizes(input: &Path) -> (Output, Vec<Value>) {
    let output_path = temp_path("page-sizes", "jsonl");
    let _cleanup = Cleanup(vec![output_path.clone()]);
    let result = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["page-sizes", "--input"])
        .arg(input)
        .args(["--output"])
        .arg(&output_path)
        .output()
        .unwrap();
    let lines = if result.status.success() {
        fs::read_to_string(&output_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    } else {
        Vec::new()
    };
    (result, lines)
}

fn error_code(output: &Output) -> String {
    assert!(!output.status.success(), "expected failure, got success");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let envelope: Value = serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("invalid error envelope ({error}): {stderr}"));
    envelope["code"].as_str().unwrap().to_string()
}

fn assert_repaired_leaves(
    label: &str,
    input_bytes: &[u8],
    expected_existing_leaves: &[(u32, u16)],
    expected_total_pages: usize,
) -> Vec<u8> {
    let input_path = temp_path(label, "pdf");
    let output_path = temp_path(&format!("{label}-repaired"), "pdf");
    let _cleanup = Cleanup(vec![input_path.clone(), output_path.clone()]);
    fs::write(&input_path, input_bytes).unwrap();

    let admission = run_append_admission(&input_path);
    assert_eq!(
        admission["verdict"].as_str(),
        Some("repairable"),
        "{label}: expected repairable: {admission}"
    );
    assert_eq!(
        admission["repairKind"].as_str(),
        Some("page-tree"),
        "{label}: expected page-tree repairKind: {admission}"
    );

    let repair = run_repair_page_tree(&input_path, &output_path);
    assert!(
        repair.status.success(),
        "{label}: repair-page-tree failed: {}",
        String::from_utf8_lossy(&repair.stderr)
    );

    let repaired_bytes = fs::read(&output_path).unwrap();
    assert!(
        repaired_bytes.starts_with(input_bytes),
        "{label}: native repair must preserve input as exact incremental byte prefix"
    );

    // Second open must be clean (`appendable`).
    let after = run_append_admission(&output_path);
    assert_eq!(
        after["verdict"].as_str(),
        Some("appendable"),
        "{label}: repaired PDF must be appendable on second open: {after}"
    );

    // Verify native page-sizes succeeds with exact page count.
    let (sizes_res, lines) = run_page_sizes(&output_path);
    assert!(
        sizes_res.status.success(),
        "{label}: page-sizes failed after repair: {}",
        String::from_utf8_lossy(&sizes_res.stderr)
    );
    assert_eq!(
        lines[0]["pageCount"].as_u64(),
        Some(expected_total_pages as u64),
        "{label}: pageCount mismatch"
    );

    // Verify leaf object IDs in lopdf (same tree structure PDF.js reads).
    let doc = Document::load(&output_path).unwrap();
    let pages = doc.get_pages();
    assert_eq!(
        pages.len(),
        expected_total_pages,
        "{label}: lopdf page count"
    );
    let actual_ids: Vec<(u32, u16)> = pages.values().copied().collect();
    for (idx, &expected) in expected_existing_leaves.iter().enumerate() {
        if expected != (0, 0) {
            assert_eq!(
                actual_ids[idx],
                expected,
                "{label}: leaf {} must retain original object ID",
                idx + 1
            );
        }
    }
    repaired_bytes
}

#[test]
fn repairs_all_five_page_tree_classes_natively_and_preserves_identities_and_reals() {
    let stream_obj = "<< /Length 25 >>\nstream\n0 0 0 rg 10 10 30 40 re f\nendstream";
    let page3 = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200.1234567 100] /Resources << >> /Contents 5 0 R >>";
    let page4 =
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 120] /Resources << >> /Contents 5 0 R >>";

    // 1. count-subtree: intermediate node 9 declares 2 but contains 1 leaf.
    let count_subtree = build_classic_pdf(
        &[
            (1, 0, "<< /Type /Catalog /Pages 2 0 R /Outlines 6 0 R /AcroForm 7 0 R >>"),
            (2, 0, "<< /Type /Pages /Kids [9 0 R 4 0 R] /Count 2 >>"),
            (3, 0, "<< /Type /Page /Parent 9 0 R /MediaBox [0 0 200 100] /Resources << >> /Contents 5 0 R >>"),
            (4, 0, page4),
            (5, 0, stream_obj),
            (6, 0, "<< /Type /Outlines /Count 0 >>"),
            (7, 0, "<< /Fields [] >>"),
            (9, 0, "<< /Type /Pages /Parent 2 0 R /Kids [3 0 R] /Count 2 >>"),
        ],
        1,
        &[],
    );
    let repaired = assert_repaired_leaves("count-subtree", &count_subtree, &[(3, 0), (4, 0)], 2);
    let doc = Document::load_mem(&repaired).unwrap();
    let catalog = doc.catalog().unwrap();
    assert_eq!(
        catalog.get(b"Outlines").unwrap().as_reference().unwrap(),
        (6, 0)
    );
    assert_eq!(
        catalog.get(b"AcroForm").unwrap().as_reference().unwrap(),
        (7, 0)
    );

    // 2. direct-page: inline page dictionary in /Kids with high-precision real in MediaBox.
    let direct_page = build_classic_pdf(
        &[
            (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
            (
                2,
                0,
                "<< /Type /Pages /Kids [<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612.1234567 792] /Resources << >> /Contents 5 0 R >> 4 0 R] /Count 2 >>",
            ),
            (4, 0, page4),
            (5, 0, stream_obj),
        ],
        1,
        &[],
    );
    let repaired_direct = assert_repaired_leaves("direct-page", &direct_page, &[(0, 0), (4, 0)], 2);
    let appended_tail = &repaired_direct[direct_page.len()..];
    assert!(
        String::from_utf8_lossy(appended_tail).contains("612.1234567"),
        "promoted inline page must preserve original real spelling: {}",
        String::from_utf8_lossy(appended_tail)
    );

    // 3a. missing-root-type
    let missing_root = build_classic_pdf(
        &[
            (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, 0, "<< /Kids [3 0 R 4 0 R] /Count 2 >>"),
            (3, 0, page3),
            (4, 0, page4),
            (5, 0, stream_obj),
        ],
        1,
        &[],
    );
    assert_repaired_leaves("missing-root-type", &missing_root, &[(3, 0), (4, 0)], 2);

    // 3b. missing-intermediate-type
    let missing_intermediate = build_classic_pdf(
        &[
            (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, 0, "<< /Type /Pages /Kids [9 0 R 4 0 R] /Count 2 >>"),
            (3, 0, "<< /Type /Page /Parent 9 0 R /MediaBox [0 0 200 100] /Resources << >> /Contents 5 0 R >>"),
            (4, 0, page4),
            (5, 0, stream_obj),
            (9, 0, "<< /Parent 2 0 R /Kids [3 0 R] /Count 1 >>"),
        ],
        1,
        &[],
    );
    assert_repaired_leaves(
        "missing-intermediate-type",
        &missing_intermediate,
        &[(3, 0), (4, 0)],
        2,
    );

    // 3c. missing-page-type (with high-precision MediaBox real preserved!)
    let missing_page = build_classic_pdf(
        &[
            (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, 0, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>"),
            (3, 0, "<< /Parent 2 0 R /MediaBox [0 0 200.9876543 100] /Resources << >> /Contents 5 0 R >>"),
            (4, 0, page4),
            (5, 0, stream_obj),
        ],
        1,
        &[],
    );
    let repaired_missing_page =
        assert_repaired_leaves("missing-page-type", &missing_page, &[(3, 0), (4, 0)], 2);
    assert!(
        String::from_utf8_lossy(&repaired_missing_page[missing_page.len()..])
            .contains("200.9876543"),
        "reserialized untyped page must preserve original real spelling"
    );

    // 4. count-over: root declares 3, contains 2 leaves.
    let count_over = build_classic_pdf(
        &[
            (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, 0, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 3 >>"),
            (3, 0, page3),
            (4, 0, page4),
            (5, 0, stream_obj),
        ],
        1,
        &[],
    );
    assert_repaired_leaves("count-over", &count_over, &[(3, 0), (4, 0)], 2);

    // 5a. L-26 three-page control with null/free middle kid + indirect /Kids array!
    let l26_middle = build_classic_pdf(
        &[
            (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, 0, "<< /Type /Pages /Kids 8 0 R /Count 3 >>"),
            (3, 0, page3),
            (4, 0, page4),
            (5, 0, stream_obj),
            (8, 0, "[3 0 R 9 0 R 4 0 R]"),
        ],
        1,
        &[9],
    );
    let repaired_l26 = assert_repaired_leaves(
        "l26-null-middle-indirect-kids",
        &l26_middle,
        &[(3, 0), (4, 0)],
        2,
    );
    // Original indirect /Kids object 8 0 R must NOT be rewritten.
    let tail_text = String::from_utf8_lossy(&repaired_l26[l26_middle.len()..]);
    assert!(
        !tail_text.contains("8 0 obj"),
        "indirect /Kids array 8 0 must stay untouched: {tail_text}"
    );

    // 5b. L-26 sole invalid kid (`freed-if-referenced`): admission = repairable(page-tree), repair = no-pages!
    let l26_sole_free = build_classic_pdf(
        &[
            (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, 0, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        ],
        1,
        &[3],
    );
    let sole_in = temp_path("l26-sole-free", "pdf");
    let sole_out = temp_path("l26-sole-free-out", "pdf");
    let _cleanup = Cleanup(vec![sole_in.clone(), sole_out.clone()]);
    fs::write(&sole_in, &l26_sole_free).unwrap();
    let sole_adm = run_append_admission(&sole_in);
    assert_eq!(sole_adm["verdict"].as_str(), Some("repairable"));
    assert_eq!(sole_adm["repairKind"].as_str(), Some("page-tree"));
    let sole_res = run_repair_page_tree(&sole_in, &sole_out);
    assert_eq!(error_code(&sole_res), "no-pages");
    assert!(
        !sole_out.exists(),
        "no-pages refusal must not write output file"
    );

    // 5c. Compressed object-stream page dict missing /Type on xref stream base.
    let compressed_missing_type = build_xref_stream_pdf_with_compressed_page(
        "<< /Type /Pages /Kids [3 0 R] /Count 2 >>",
        "<< /Parent 2 0 R /MediaBox [0 0 250 150] /Resources << >> /Contents 4 0 R >>",
        &[],
    );
    assert_repaired_leaves(
        "xref-stream-compressed-page",
        &compressed_missing_type,
        &[(3, 0)],
        1,
    );
}

#[test]
fn decision_d2_vetoes_root_undercount_and_unsupported_damage_keeps_existing_verdict() {
    let stream_obj = "<< /Length 25 >>\nstream\n0 0 0 rg 10 10 30 40 re f\nendstream";
    let page3 =
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << >> /Contents 5 0 R >>";
    let page4 =
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 120] /Resources << >> /Contents 5 0 R >>";

    let cases: [(&str, Vec<u8>); 6] = [
        // Root undercount alone (D-2).
        (
            "count-under",
            build_classic_pdf(
                &[
                    (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
                    (2, 0, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 1 >>"),
                    (3, 0, page3),
                    (4, 0, page4),
                    (5, 0, stream_obj),
                ],
                1,
                &[],
            ),
        ),
        // Mixed root undercount + missing /Type -> D-2 vetoes the ENTIRE plan.
        (
            "count-under-mixed-missing-type",
            build_classic_pdf(
                &[
                    (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
                    (2, 0, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 1 >>"),
                    (3, 0, "<< /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << >> /Contents 5 0 R >>"),
                    (4, 0, page4),
                    (5, 0, stream_obj),
                ],
                1,
                &[],
            ),
        ),
        // count-zero (declared 0, 1 leaf) -> D-2 veto, stays appendable so L-70 refuses on open.
        (
            "count-zero",
            build_classic_pdf(
                &[
                    (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
                    (2, 0, "<< /Type /Pages /Kids [3 0 R] /Count 0 >>"),
                    (3, 0, page3),
                    (5, 0, stream_obj),
                ],
                1,
                &[],
            ),
        ),
        // Shared node (DAG) alongside count-over -> unsupported.
        (
            "shared-node",
            build_classic_pdf(
                &[
                    (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
                    (2, 0, "<< /Type /Pages /Kids [3 0 R 3 0 R] /Count 3 >>"),
                    (3, 0, page3),
                    (5, 0, stream_obj),
                ],
                1,
                &[],
            ),
        ),
        // Removing null kid would create flat-count ordinal ambiguity:
        // [page3(1), empty(0), page4(1), pair(2), null] -> after removing null: 4 kids, count 4, page4 at index 2 has running 1!
        (
            "l26-creating-ordinal-ambiguity",
            build_classic_pdf(
                &[
                    (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
                    (2, 0, "<< /Type /Pages /Kids [3 0 R 6 0 R 4 0 R 7 0 R null] /Count 5 >>"),
                    (3, 0, page3),
                    (4, 0, page4),
                    (5, 0, stream_obj),
                    (6, 0, "<< /Type /Pages /Parent 2 0 R /Kids [] /Count 0 >>"),
                    (7, 0, "<< /Type /Pages /Parent 2 0 R /Kids [8 0 R 9 0 R] /Count 2 >>"),
                    (8, 0, "<< /Type /Page /Parent 7 0 R /MediaBox [0 0 200 100] /Resources << >> /Contents 5 0 R >>"),
                    (9, 0, "<< /Type /Page /Parent 7 0 R /MediaBox [0 0 200 100] /Resources << >> /Contents 5 0 R >>"),
                ],
                1,
                &[],
            ),
        ),
        // Mismatched /Parent alongside count-over -> unsupported.
        (
            "bad-parent-with-count-over",
            build_classic_pdf(
                &[
                    (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
                    (2, 0, "<< /Type /Pages /Kids [3 0 R] /Count 2 >>"),
                    (3, 0, "<< /Type /Page /Parent 9 0 R /MediaBox [0 0 200 100] /Resources << >> /Contents 5 0 R >>"),
                    (5, 0, stream_obj),
                    (9, 0, "<< /Type /Pages /Kids [] /Count 0 >>"),
                ],
                1,
                &[],
            ),
        ),
    ];

    for (label, bytes) in cases {
        let path = temp_path(label, "pdf");
        let _cleanup = Cleanup(vec![path.clone()]);
        fs::write(&path, &bytes).unwrap();
        let admission = run_append_admission(&path);
        assert_eq!(
            admission["verdict"].as_str(),
            Some("appendable"),
            "{label}: unsupported/D-2 case must NOT be classified repairable: {admission}"
        );
    }
}

#[test]
fn mixed_xref_and_page_tree_damage_repairs_in_two_bounded_steps_preserving_streams() {
    let raw_stream_bytes = b"0 0 0 rg 10 10 30 40 re f";
    let stream_obj = format!(
        "<< /Length {} >>\nstream\n{}\nendstream",
        raw_stream_bytes.len(),
        std::str::from_utf8(raw_stream_bytes).unwrap()
    );
    let clean_base = build_classic_pdf(
        &[
            (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, 0, "<< /Type /Pages /Kids [3 0 R] /Count 2 >>"),
            (3, 0, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << >> /Contents 4 0 R >>"),
            (4, 0, &stream_obj),
        ],
        1,
        &[],
    );
    // Corrupt startxref so xref damage takes priority first.
    let marker = clean_base
        .windows(b"startxref".len())
        .rposition(|w| w == b"startxref")
        .unwrap();
    let mut mixed = clean_base[..marker].to_vec();
    mixed.extend_from_slice(b"startxref\n1\n%%EOF\n");

    let input_path = temp_path("mixed-input", "pdf");
    let qpdf_path = temp_path("mixed-qpdf", "pdf");
    let final_path = temp_path("mixed-final", "pdf");
    let _cleanup = Cleanup(vec![
        input_path.clone(),
        qpdf_path.clone(),
        final_path.clone(),
    ]);
    fs::write(&input_path, &mixed).unwrap();

    // Step 1: admission reports xref damage first.
    let adm1 = run_append_admission(&input_path);
    assert_eq!(adm1["verdict"].as_str(), Some("repairable"));
    assert_eq!(adm1["repairKind"].as_str(), Some("xref"));

    // Run plain qpdf rewrite with L-29b `--stream-data=preserve`.
    let qpdf = external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf");
    let qpdf_out = Command::new(&qpdf)
        .args(["--stream-data=preserve"])
        .arg(&input_path)
        .arg(&qpdf_path)
        .output()
        .unwrap();
    assert!(matches!(qpdf_out.status.code(), Some(0 | 3)));

    // Step 2: admission now reports page-tree damage (`count-over`).
    let adm2 = run_append_admission(&qpdf_path);
    assert_eq!(adm2["verdict"].as_str(), Some("repairable"));
    assert_eq!(adm2["repairKind"].as_str(), Some("page-tree"));

    // Step 3: native page-tree repair fixes the tree; stream bytes remain untouched.
    let repair = run_repair_page_tree(&qpdf_path, &final_path);
    assert!(
        repair.status.success(),
        "repair-page-tree failed: {}",
        String::from_utf8_lossy(&repair.stderr)
    );
    let adm3 = run_append_admission(&final_path);
    assert_eq!(adm3["verdict"].as_str(), Some("appendable"));

    let final_doc = Document::load(&final_path).unwrap();
    let page_id = *final_doc.get_pages().get(&1).unwrap();
    let contents_ref = final_doc
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Contents")
        .unwrap()
        .as_reference()
        .unwrap();
    let contents_stream = final_doc
        .get_object(contents_ref)
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(
        contents_stream.content.as_slice(),
        raw_stream_bytes,
        "L-29b --stream-data=preserve + native repair must keep stream bytes identical"
    );
}
