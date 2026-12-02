#[path = "../../test-support/external_tool.rs"]
mod external_tool;

use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ws08c")
        .join(name)
}

fn temp_path(label: &str, extension: &str) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "evb-pdf-page-ops-ws08c-{label}-{}-{nonce}-{seq}.{extension}",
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

fn run_pdf_conformance(input: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["pdf-conformance", "--input"])
        .arg(input)
        .output()
        .unwrap()
}

fn assert_single_200_page(input: &Path, label: &str) {
    let (result, lines) = run_page_sizes(input);
    assert!(
        result.status.success(),
        "{label}: page-sizes failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(lines.len() >= 2, "{label}: expected header + page chunk");
    assert_eq!(
        lines[0]["pageCount"].as_u64(),
        Some(1),
        "{label}: pageCount"
    );
    let pages = lines[1]["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 1, "{label}: expected 1 page");
    assert_eq!(
        pages[0]["widthPoints"].as_f64(),
        Some(200.0),
        "{label}: widthPoints"
    );
    assert_eq!(
        pages[0]["heightPoints"].as_f64(),
        Some(200.0),
        "{label}: heightPoints"
    );

    let conformance = run_pdf_conformance(input);
    assert!(
        conformance.status.success(),
        "{label}: pdf-conformance failed: {}",
        String::from_utf8_lossy(&conformance.stderr)
    );
}

fn error_code(output: &Output) -> String {
    assert!(
        !output.status.success(),
        "expected command failure, got success"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let envelope: Value = serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("invalid native error envelope ({error}): {stderr}"));
    envelope["code"].as_str().unwrap().to_string()
}

/// Builds a minimal single-page PDF with an object stream (object 5) containing
/// page object 3, with customizable `/First` value and raw stream header bytes.
fn build_objstm_pdf(
    first_expr: &str,
    extra_obj6: Option<&str>,
    header: &[u8],
    compressed_entries: &[(u32, u32, u16)],
) -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n%\xf0\xf1\xf2\xf3\n".to_vec();
    let o1 = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let o2 = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let o4 = pdf.len();
    pdf.extend_from_slice(
        b"4 0 obj\n<< /Length 25 >>\nstream\n0 0 0 rg 10 10 30 40 re f\nendstream\nendobj\n",
    );

    let page_body =
        b"<< /Type /Page /Parent 2 0 R /Resources << >> /MediaBox [0 0 200 200] /Contents 4 0 R >>";
    let mut stream_data = Vec::with_capacity(header.len() + page_body.len());
    stream_data.extend_from_slice(header);
    stream_data.extend_from_slice(page_body);

    let o5 = pdf.len();
    pdf.extend_from_slice(
        format!(
            "5 0 obj\n<< /Length {} /Type /ObjStm /First {first_expr} /N 1 >>\nstream\n",
            stream_data.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&stream_data);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let o6 = extra_obj6.map(|body| {
        let offset = pdf.len();
        pdf.extend_from_slice(format!("6 0 obj\n{body}\nendobj\n").as_bytes());
        offset
    });

    let xref_num = if o6.is_some() { 7_u32 } else { 6_u32 };
    let size = xref_num + 1;
    let xref_offset = pdf.len();

    let mut rows = Vec::new();
    for num in 0..size {
        let (kind, field2, field3): (u8, u32, u16) = if num == 0 {
            (0, 0, 65535)
        } else if num == 1 {
            (1, o1 as u32, 0)
        } else if num == 2 {
            (1, o2 as u32, 0)
        } else if num == 4 {
            (1, o4 as u32, 0)
        } else if num == 5 {
            (1, o5 as u32, 0)
        } else if num == 6 && o6.is_some() {
            (1, o6.unwrap() as u32, 0)
        } else if num == xref_num {
            (1, xref_offset as u32, 0)
        } else if let Some(&(_, container, slot)) =
            compressed_entries.iter().find(|&&(n, _, _)| n == num)
        {
            (2, container, slot)
        } else {
            (0, 0, 0)
        };
        rows.push(kind);
        rows.extend_from_slice(&field2.to_be_bytes());
        rows.extend_from_slice(&field3.to_be_bytes());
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

#[test]
fn l27_wide_xref_w_is_repairable_and_entry_count_ceiling_stays_limited() {
    let fixture = fixture_path("width-1-9-2.pdf");
    let admission = run_append_admission(&fixture);
    assert_eq!(
        admission["verdict"].as_str(),
        Some("repairable"),
        "width-1-9-2.pdf must classify as repairable: {admission}"
    );

    // Repair with qpdf and confirm the repaired output is appendable and readable.
    let qpdf = external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf");
    let repaired = temp_path("width-1-9-2-repaired", "pdf");
    let _cleanup = Cleanup(vec![repaired.clone()]);
    let qpdf_out = Command::new(&qpdf)
        .arg(&fixture)
        .arg(&repaired)
        .output()
        .unwrap();
    assert!(
        matches!(qpdf_out.status.code(), Some(0 | 3)),
        "qpdf repair failed ({:?}): {}",
        qpdf_out.status.code(),
        String::from_utf8_lossy(&qpdf_out.stderr)
    );
    let repaired_admission = run_append_admission(&repaired);
    assert_eq!(
        repaired_admission["verdict"].as_str(),
        Some("appendable"),
        "qpdf-repaired width-1-9-2.pdf must be appendable: {repaired_admission}"
    );
    assert_single_200_page(&repaired, "width-1-9-2 repaired");

    // Wrong /W arity (width_count != 3) is also repairable, not limited.
    let wrong_arity = temp_path("wrong-w-arity", "pdf");
    let entry_bomb = temp_path("entry-count-bomb", "pdf");
    let size_bomb = temp_path("size-ceiling-bomb", "pdf");
    let _controls = Cleanup(vec![
        wrong_arity.clone(),
        entry_bomb.clone(),
        size_bomb.clone(),
    ]);

    let wrong_arity_pdf = b"%PDF-1.7\n1 0 obj\n<< /Type /XRef /Size 2 /W [1 4] /Root 1 0 R /Length 0 >>\nstream\n\nendstream\nendobj\nstartxref\n9\n%%EOF\n";
    fs::write(&wrong_arity, wrong_arity_pdf).unwrap();
    let wrong_arity_admission = run_append_admission(&wrong_arity);
    assert_eq!(
        wrong_arity_admission["verdict"].as_str(),
        Some("repairable"),
        "wrong /W arity must be repairable: {wrong_arity_admission}"
    );

    // Real entry-count and /Size ceilings must remain limited.
    let entry_bomb_pdf = b"%PDF-1.7\n1 0 obj\n<< /Type /XRef /Size 2 /Index [0 1000001] /W [0 0 0] /Root 1 0 R /Length 0 >>\nstream\n\nendstream\nendobj\nstartxref\n9\n%%EOF\n";
    fs::write(&entry_bomb, entry_bomb_pdf).unwrap();
    let entry_bomb_admission = run_append_admission(&entry_bomb);
    assert_eq!(
        entry_bomb_admission["verdict"].as_str(),
        Some("limited"),
        "entry-count ceiling control must remain limited: {entry_bomb_admission}"
    );

    let size_bomb_pdf = b"%PDF-1.7\n1 0 obj\n<< /Type /XRef /Size 1000001 /W [0 0 0] /Root 1 0 R /Length 0 >>\nstream\n\nendstream\nendobj\nstartxref\n9\n%%EOF\n";
    fs::write(&size_bomb, size_bomb_pdf).unwrap();
    let size_bomb_admission = run_append_admission(&size_bomb);
    assert_eq!(
        size_bomb_admission["verdict"].as_str(),
        Some("limited"),
        "/Size ceiling control must remain limited: {size_bomb_admission}"
    );
}

#[test]
fn l28_indexed_reader_tokenizes_startxref_across_comments_and_large_tails() {
    let marker_comment = fixture_path("tail-marker-comment.pdf");
    let startxref_comment = fixture_path("startxref-comment.pdf");

    // Synthesize exact tail-65536 and tail-70000 fixtures from the 540-byte base
    // prefix shared by tail-marker-comment.pdf (before its trailing comment).
    let marker_bytes = fs::read(&marker_comment).unwrap();
    let eof_end = marker_bytes
        .windows(b"%%EOF\n".len())
        .rposition(|window| window == b"%%EOF\n")
        .unwrap()
        + b"%%EOF\n".len();
    let base_prefix = &marker_bytes[..eof_end];
    assert_eq!(base_prefix.len(), 540);

    let tail_65536 = temp_path("tail-65536", "pdf");
    let tail_70000 = temp_path("tail-70000", "pdf");
    let tail_over_1mib = temp_path("tail-over-1mib", "pdf");
    let _cleanup = Cleanup(vec![
        tail_65536.clone(),
        tail_70000.clone(),
        tail_over_1mib.clone(),
    ]);

    for (path, pad_len) in [
        (&tail_65536, 65_536_usize),
        (&tail_70000, 70_000_usize),
        (&tail_over_1mib, 1024 * 1024 + 64),
    ] {
        let mut bytes = Vec::with_capacity(base_prefix.len() + pad_len);
        bytes.extend_from_slice(base_prefix);
        bytes.resize(bytes.len() + pad_len, b' ');
        fs::write(path, bytes).unwrap();
    }

    for (label, path) in [
        ("tail-65536", tail_65536.as_path()),
        ("tail-70000", tail_70000.as_path()),
        ("tail-marker-comment", marker_comment.as_path()),
        ("startxref-comment", startxref_comment.as_path()),
    ] {
        assert_single_200_page(path, label);
        // Reader windows still disagree for append admission (terminal_xref.rs untouched).
        let admission = run_append_admission(path);
        assert_eq!(
            admission["verdict"].as_str(),
            Some("repairable"),
            "{label}: append-admission must remain repairable: {admission}"
        );
    }

    // Trailing data past the 1 MiB cap stays bounded and refused.
    let (over_result, _) = run_page_sizes(&tail_over_1mib);
    assert_eq!(error_code(&over_result), "corrupt-xref");
}

#[test]
fn l68_object_stream_header_accepts_null_comment_and_indirect_first() {
    for name in [
        "obj-null-separator.pdf",
        "obj-comment-separator.pdf",
        "obj-indirect-first.pdf",
    ] {
        let path = fixture_path(name);
        assert_single_200_page(&path, name);
    }

    // Glued `%` comment with non-UTF-8 bytes inside the comment is skipped cleanly.
    let glued_comment_path = temp_path("obj-glued-nonutf8-comment", "pdf");
    let direct_oor_path = temp_path("obj-direct-first-oor", "pdf");
    let indirect_oor_path = temp_path("obj-indirect-first-oor", "pdf");
    let indirect_neg_path = temp_path("obj-indirect-first-neg", "pdf");
    let indirect_self_path = temp_path("obj-indirect-first-self", "pdf");
    let _cleanup = Cleanup(vec![
        glued_comment_path.clone(),
        direct_oor_path.clone(),
        indirect_oor_path.clone(),
        indirect_neg_path.clone(),
        indirect_self_path.clone(),
    ]);

    let glued_header = b"3%\xff\xfe\r0 ";
    let glued_pdf = build_objstm_pdf(
        &glued_header.len().to_string(),
        None,
        glued_header,
        &[(3, 5, 0)],
    );
    fs::write(&glued_comment_path, glued_pdf).unwrap();
    assert_single_200_page(&glued_comment_path, "obj-glued-nonutf8-comment");

    // Out-of-range direct /First control must still be refused.
    let direct_oor_pdf = build_objstm_pdf("9999", None, b"3 0 ", &[(3, 5, 0)]);
    fs::write(&direct_oor_path, direct_oor_pdf).unwrap();
    let (res, _) = run_page_sizes(&direct_oor_path);
    assert_eq!(error_code(&res), "corrupt-xref");

    // Out-of-range indirect /First control must still be refused.
    let indirect_oor_pdf = build_objstm_pdf("6 0 R", Some("9999"), b"3 0 ", &[(3, 5, 0)]);
    fs::write(&indirect_oor_path, indirect_oor_pdf).unwrap();
    let (res, _) = run_page_sizes(&indirect_oor_path);
    assert_eq!(error_code(&res), "corrupt-xref");

    // Negative indirect /First control must still be refused.
    let indirect_neg_pdf = build_objstm_pdf("6 0 R", Some("-1"), b"3 0 ", &[(3, 5, 0)]);
    fs::write(&indirect_neg_path, indirect_neg_pdf).unwrap();
    let (res, _) = run_page_sizes(&indirect_neg_path);
    assert_eq!(error_code(&res), "corrupt-xref");

    // Self-referential indirect /First inside the same object stream must be refused.
    let indirect_self_pdf = build_objstm_pdf("6 0 R", None, b"3 0 ", &[(3, 5, 0), (6, 5, 1)]);
    fs::write(&indirect_self_path, indirect_self_pdf).unwrap();
    let (res, _) = run_page_sizes(&indirect_self_path);
    assert_eq!(error_code(&res), "corrupt-xref");
}
