#[path = "../../test-support/external_tool.rs"]
mod external_tool;

use lopdf::Document;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MODIFIED_AT: &str = "D:20261202000000Z";

fn temp_path(label: &str, extension: &str) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "evb-pdf-page-ops-ws12b-l53-{label}-{}-{nonce}-{seq}.{extension}",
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

fn build_minimal_classic_pdf(header_version: &str, catalog_version: Option<&str>) -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(format!("%PDF-{header_version}\n").as_bytes());
    pdf.extend_from_slice(b"%\xFF\xFF\xFF\xFF\n");
    let off1 = pdf.len();
    let catalog_entry = match catalog_version {
        Some(version) => {
            format!("1 0 obj\n<< /Type /Catalog /Version /{version} /Pages 2 0 R >>\nendobj\n")
        }
        None => "1 0 obj\n<< /Type /Catalog /Pages 2 0 R  >>\nendobj\n".to_string(),
    };
    pdf.extend_from_slice(catalog_entry.as_bytes());
    let off2 = pdf.len();
    pdf.extend_from_slice(
        b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] /MediaBox [0 0 240 180] /Resources << >>  >>\nendobj\n",
    );
    let off3 = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots []  >>\nendobj\n",
    );
    let off4 = pdf.len();
    pdf.extend_from_slice(b"4 0 obj\n<< /Length 0  >>\nstream\n\nendstream\nendobj\n");
    let xref_off = pdf.len();
    pdf.extend_from_slice(
        format!(
            "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

fn run_append_note(pdf_path: &Path, payload: &Value) {
    let mutations_path = temp_path("mutations", "json");
    let _cleanup = Cleanup(vec![mutations_path.clone()]);
    fs::write(&mutations_path, serde_json::to_vec(payload).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["save-mutations", "--append", "--input"])
        .arg(pdf_path)
        .arg("--output")
        .arg(pdf_path)
        .arg("--mutations-file")
        .arg(&mutations_path)
        .args(["--modified-at", MODIFIED_AT])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "save-mutations --append failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_qpdf_check_clean(pdf_path: &Path) {
    let qpdf = external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf");
    let output = Command::new(&qpdf)
        .arg("--check")
        .arg(pdf_path)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "qpdf --check failed ({:?}):\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_append_writes_valid_qpdf_checked_note_appearance_only_for_pdf_2_0() {
    let payload = json!({
        "notes": [{
            "pageIndex": 0,
            "stableKey": "pdf2-note",
            "text": "New PDF 2.0 note",
            "markerRect": { "left": 0.1, "top": 0.2, "width": 0.08, "height": 0.1 }
        }]
    });

    for (label, header, catalog_ver) in [
        ("header-2.0", "2.0", None),
        ("catalog-2.0", "1.7", Some("2.0")),
    ] {
        let pdf_path = temp_path(label, "pdf");
        let _cleanup = Cleanup(vec![pdf_path.clone()]);
        let base = build_minimal_classic_pdf(header, catalog_ver);
        fs::write(&pdf_path, &base).unwrap();

        run_append_note(&pdf_path, &payload);
        assert_qpdf_check_clean(&pdf_path);

        let doc = Document::load(&pdf_path).unwrap();
        let text_dict = doc.get_dictionary((5, 0)).unwrap();
        assert_eq!(
            text_dict.get(b"Subtype").unwrap().as_name().unwrap(),
            b"Text"
        );
        assert_eq!(text_dict.get(b"Name").unwrap().as_name().unwrap(), b"Note");
        let ap_ref = text_dict
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap()
            .as_reference()
            .unwrap();
        let ap_stream = doc.get_object(ap_ref).unwrap().as_stream().unwrap();
        assert_eq!(
            ap_stream.dict.get(b"Subtype").unwrap().as_name().unwrap(),
            b"Form"
        );
        assert!(
            String::from_utf8_lossy(&ap_stream.content).contains("1 1 0 rg"),
            "{label}: expected Note icon fill in AP stream"
        );
        let popup_dict = doc.get_dictionary((6, 0)).unwrap();
        assert_eq!(
            popup_dict.get(b"Subtype").unwrap().as_name().unwrap(),
            b"Popup"
        );
        assert!(
            popup_dict.get(b"AP").is_err(),
            "{label}: Popup must omit /AP"
        );
    }

    // PDF 1.7 control: qpdf --check exits 0 and appended bytes are 100% identical to pre-L-53 output.
    let pdf17_path = temp_path("control-1.7", "pdf");
    let _cleanup = Cleanup(vec![pdf17_path.clone()]);
    let base17 = build_minimal_classic_pdf("1.7", None);
    fs::write(&pdf17_path, &base17).unwrap();
    run_append_note(&pdf17_path, &payload);
    assert_qpdf_check_clean(&pdf17_path);

    let after17 = fs::read(&pdf17_path).unwrap();
    assert!(after17.starts_with(&base17));
    let actual_revision = std::str::from_utf8(&after17[base17.len()..]).unwrap();
    // Incremental save mints an equal 16-byte trailer /ID pair when the source omits /ID.
    let id_start = actual_revision
        .find("/ID[<")
        .expect("expected minted trailer /ID in incremental PDF 1.7 append");
    let id_end = actual_revision[id_start..]
        .find(">]")
        .map(|offset| id_start + offset + 2)
        .expect("expected closing >] for trailer /ID");
    let id_fragment = &actual_revision[id_start..id_end];
    let hex_pair = id_fragment
        .strip_prefix("/ID[<")
        .and_then(|s| s.strip_suffix(">]"))
        .expect("malformed /ID fragment");
    let (id0, id1) = hex_pair
        .split_once("><")
        .expect("expected two hex strings in /ID");
    assert_eq!(id0.len(), 32);
    assert_eq!(id0, id1);
    assert!(id0.bytes().all(|b| b.is_ascii_hexdigit()));
    let normalized_revision = format!(
        "{}{}",
        &actual_revision[..id_start],
        &actual_revision[id_end..]
    );
    let expected_revision = concat!(
        "3 0 obj\n<</Type/Page/Parent 2 0 R/Contents 4 0 R/Annots[5 0 R 6 0 R]>>\nendobj\n",
        "5 0 obj\n<</Type/Annot/Subtype/Text/Name/Note/F 4/Rect[23.6 125 43.6 145]/Contents<FEFF004E00650077002000500044004600200032002E00300020006E006F00740065>/T<FEFF>/M(D:20261202000000Z)/CreationDate(D:20261202000000Z)/NM<FEFF0070006400660032002D006E006F00740065>/Open false/P 3 0 R/Popup 6 0 R>>\nendobj\n",
        "6 0 obj\n<</Type/Annot/Subtype/Popup/F 28/Parent 5 0 R/Rect[23.6 125 43.6 145]/Contents<FEFF004E00650077002000500044004600200032002E00300020006E006F00740065>/M(D:20261202000000Z)/T<FEFF>/P 3 0 R>>\nendobj\n",
        "xref\n3 1\n0000000452 00000 n \n5 2\n0000000530 00000 n \n0000000828 00000 n \n",
        "trailer\n<</Root 1 0 R/Prev 289/Size 7>>\nstartxref\n1031\n%%EOF"
    );
    assert_eq!(normalized_revision, expected_revision);
}
