use super::external_tool;
use super::requests::{self, Op, Reply};

use lopdf::{Dictionary, Stream};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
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
        "evb-pdf-page-ops-ws10-{label}-{}-{nonce}-{seq}.{extension}",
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

fn run_conformance(input: &Path, flags: u32) -> Reply {
    requests::run(Op::Conformance, &[input], None, flags, &[], b"")
}

fn conformance_json(input: &Path, flags: u32) -> Value {
    let output = run_conformance(input, flags);
    assert!(
        output.is_ok(),
        "pdf-conformance failed for {}: {}",
        input.display(),
        String::from_utf8_lossy(&output.error)
    );
    serde_json::from_slice(&output.data).unwrap()
}

fn error_code(output: &Reply) -> String {
    assert!(!output.is_ok(), "expected failure, got success");
    let stderr = String::from_utf8_lossy(&output.error);
    let envelope: Value = serde_json::from_str(stderr.trim())
        .unwrap_or_else(|err| panic!("invalid error JSON ({err}): {stderr}"));
    envelope["code"].as_str().unwrap().to_string()
}

fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut stream = Stream::new(Dictionary::new(), data.to_vec());
    stream.compress().unwrap();
    assert!(
        stream.dict.has(b"Filter"),
        "expected lopdf::Stream::compress to apply FlateDecode"
    );
    stream.content
}

fn build_pdf(objects: &[(u32, Vec<u8>)], root_id: u32, extra_trailer: &str) -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n%\xf0\xf1\xf2\xf3\n".to_vec();
    let max_id = objects.iter().map(|(id, _)| *id).max().unwrap_or(0);
    let mut offsets: Vec<Option<usize>> = vec![None; (max_id + 1) as usize];
    for (id, body) in objects {
        offsets[*id as usize] = Some(pdf.len());
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_start = pdf.len();
    let size = max_id + 1;
    pdf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for slot in offsets.iter().skip(1) {
        if let Some(off) = slot {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            pdf.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root {root_id} 0 R {extra_trailer} >>\nstartxref\n{xref_start}\n%%EOF\n")
            .as_bytes(),
    );
    pdf
}

fn base_objects(catalog_extra: &str) -> Vec<(u32, Vec<u8>)> {
    vec![
        (
            1,
            format!("<< /Type /Catalog /Pages 2 0 R {catalog_extra} >>").into_bytes(),
        ),
        (2, b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /Resources << >> /MediaBox [0 0 200 200] /Contents 4 0 R >>".to_vec(),
        ),
        (
            4,
            b"<< /Length 25 >>\nstream\n0 0 0 rg 10 10 30 40 re f\nendstream".to_vec(),
        ),
    ]
}

fn metadata_stream_obj(extra_dict: &str, bytes: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "<< /Type /Metadata /Subtype /XML /Length {} {extra_dict} >>\nstream\n",
        bytes.len()
    )
    .into_bytes();
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\nendstream");
    out
}

#[test]
fn l46_l49_authoritative_catalog_xmp_variants_and_orphan_rejection() {
    let plain_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let attr_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="2" pdfaid:conformance="b"></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let alt_prefix_elem_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pa="http://www.aiim.org/pdfa/ns/id/"><pa:part>3</pa:part><pa:conformance>u</pa:conformance></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let alt_prefix_attr_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:custom="http://www.aiim.org/pdfa/ns/id/" custom:part="1" custom:conformance="a"/></rdf:RDF></x:xmpmeta>"#;
    let default_ns_elem_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns="http://www.aiim.org/pdfa/ns/id/"><part>4</part></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let default_ns_attr_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns="http://www.aiim.org/pdfa/ns/id/" part="2" conformance="B"/></rdf:RDF></x:xmpmeta>"#;
    let wrong_ns_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://example.com/not-pdfa/" pdfaid:part="2" pdfaid:conformance="B"/></rdf:RDF></x:xmpmeta>"#;
    let numeric_ref_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>&#50;</pdfaid:part><pdfaid:conformance>&#x62;</pdfaid:conformance></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let doctype_xmp = br#"<!DOCTYPE x [<!ENTITY p "2">]><x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>&p;</pdfaid:part></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let conflict_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="2" pdfaid:conformance="B"><pdfaid:part>1</pdfaid:part></rdf:Description></rdf:RDF></x:xmpmeta>"#;

    let cases: Vec<(&str, Vec<u8>, Option<&str>, &str)> = vec![
        (
            "xmp-plain",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", plain_xmp)));
                build_pdf(&objs, 1, "")
            },
            Some("PDF/A-2B"),
            "present",
        ),
        (
            "xmp-rdf-attributes",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", attr_xmp)));
                build_pdf(&objs, 1, "")
            },
            Some("PDF/A-2B"),
            "present",
        ),
        (
            "xmp-flate",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((
                    5,
                    metadata_stream_obj("/Filter /FlateDecode", &zlib_compress(plain_xmp)),
                ));
                build_pdf(&objs, 1, "")
            },
            Some("PDF/A-2B"),
            "present",
        ),
        (
            "xmp-alt-prefix-element",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", alt_prefix_elem_xmp)));
                build_pdf(&objs, 1, "")
            },
            Some("PDF/A-3U"),
            "present",
        ),
        (
            "xmp-alt-prefix-attr",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", alt_prefix_attr_xmp)));
                build_pdf(&objs, 1, "")
            },
            Some("PDF/A-1A"),
            "present",
        ),
        (
            "xmp-default-ns-element-pdfa4",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", default_ns_elem_xmp)));
                build_pdf(&objs, 1, "")
            },
            Some("PDF/A-4"),
            "present",
        ),
        (
            "xmp-default-ns-attr-ignored",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", default_ns_attr_xmp)));
                build_pdf(&objs, 1, "")
            },
            None,
            "no-claim",
        ),
        (
            "xmp-wrong-namespace",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", wrong_ns_xmp)));
                build_pdf(&objs, 1, "")
            },
            None,
            "no-claim",
        ),
        (
            "xmp-numeric-char-refs",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", numeric_ref_xmp)));
                build_pdf(&objs, 1, "")
            },
            Some("PDF/A-2B"),
            "present",
        ),
        (
            "xmp-doctype-rejected",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", doctype_xmp)));
                build_pdf(&objs, 1, "")
            },
            None,
            "malformed",
        ),
        (
            "xmp-conflicting-declarations",
            {
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", conflict_xmp)));
                build_pdf(&objs, 1, "")
            },
            None,
            "malformed",
        ),
        (
            "xmp-orphan",
            {
                let mut objs = base_objects("");
                objs.push((5, metadata_stream_obj("", plain_xmp)));
                build_pdf(&objs, 1, "")
            },
            None,
            "absent",
        ),
        (
            "xmp-over-2mib-encoded",
            {
                let mut huge = plain_xmp.to_vec();
                huge.resize(2 * 1024 * 1024 + 64, b' ');
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("", &huge)));
                build_pdf(&objs, 1, "")
            },
            None,
            "too-large",
        ),
        (
            "xmp-over-2mib-inflated-flate",
            {
                let mut huge = plain_xmp.to_vec();
                huge.resize(2 * 1024 * 1024 + 4096, b' ');
                let compressed = zlib_compress(&huge);
                assert!(compressed.len() < 100_000);
                let mut objs = base_objects("/Metadata 5 0 R");
                objs.push((5, metadata_stream_obj("/Filter /FlateDecode", &compressed)));
                build_pdf(&objs, 1, "")
            },
            None,
            "too-large",
        ),
    ];

    for (label, pdf_bytes, expected_level, expected_reason) in cases {
        let path = temp_path(label, "pdf");
        let _cleanup = Cleanup(vec![path.clone()]);
        fs::write(&path, pdf_bytes).unwrap();
        let facts = conformance_json(&path, 0);
        assert_eq!(
            facts["pdfaLevel"].as_str(),
            expected_level,
            "{label}: pdfaLevel mismatch ({facts})"
        );
        assert_eq!(
            facts["pdfaMetadataReason"].as_str(),
            Some(expected_reason),
            "{label}: pdfaMetadataReason mismatch ({facts})"
        );
        // `--with-markers` on a successful structural read must never override
        // authoritative structural XMP facts (including cap verdicts and orphan XMP).
        let with_markers = conformance_json(&path, 2);
        assert_eq!(with_markers, facts, "{label}: --with-markers drifted");
    }
}

#[test]
fn l48_wrong_typed_optional_catalog_dicts_and_unreachable_bad_object_tolerance() {
    // 1. bad-acroform + bad StructTreeRoot/Metadata/Perms read as absent while
    //    preserving valid sibling facts.
    let bad_acroform_path = temp_path("bad-acroform", "pdf");
    let bad_others_path = temp_path("bad-optional-dicts", "pdf");
    let unreachable_bad_path = temp_path("unreachable-bad-object", "pdf");
    let reachable_bad_path = temp_path("reachable-bad-object", "pdf");
    let orphan_sig_path = temp_path("orphan-sig-with-bad-orphan", "pdf");
    let _cleanup = Cleanup(vec![
        bad_acroform_path.clone(),
        bad_others_path.clone(),
        unreachable_bad_path.clone(),
        reachable_bad_path.clone(),
        orphan_sig_path.clone(),
    ]);

    let mut objs = base_objects("/AcroForm 17 /StructTreeRoot 5 0 R");
    objs.push((5, b"<< /Type /StructTreeRoot >>".to_vec()));
    fs::write(&bad_acroform_path, build_pdf(&objs, 1, "")).unwrap();
    let facts = conformance_json(&bad_acroform_path, 0);
    assert_eq!(facts["hasAcroForm"], false);
    assert_eq!(facts["hasXfa"], false);
    assert_eq!(facts["isTagged"], true);

    let objs_bad_others = base_objects(
        "/AcroForm [1 2] /StructTreeRoot 42 /Metadata << /NotAStream true >> /Perms (bad)",
    );
    fs::write(&bad_others_path, build_pdf(&objs_bad_others, 1, "")).unwrap();
    let facts = conformance_json(&bad_others_path, 0);
    assert_eq!(facts["hasAcroForm"], false);
    assert_eq!(facts["isTagged"], false);
    assert_eq!(facts["pdfaLevel"], Value::Null);
    assert_eq!(facts["pdfaMetadataReason"], "absent");

    // 2. unreachable-bad-object.pdf succeeds in Conformance mode, fails in StrictVerify.
    let mut unreachable_objs = base_objects("");
    unreachable_objs.push((5, b"<< /Broken".to_vec()));
    fs::write(&unreachable_bad_path, build_pdf(&unreachable_objs, 1, "")).unwrap();
    let facts = conformance_json(&unreachable_bad_path, 0);
    assert_eq!(facts["isSigned"], false);
    assert_eq!(facts["isEncrypted"], false);
    let strict_out = run_conformance(&unreachable_bad_path, 1);
    assert!(
        !strict_out.is_ok(),
        "StrictVerify must still reject unreachable bad objects"
    );

    // 3. Reachable bad object fails closed in Conformance mode with a non-corrupt-xref code
    //    so desktop qpdf repair cannot turn a dropped reachable object into Save authorization.
    let mut reachable_objs = base_objects("/ViewerPreferences 5 0 R");
    reachable_objs.push((5, b"<< /Broken".to_vec()));
    fs::write(&reachable_bad_path, build_pdf(&reachable_objs, 1, "")).unwrap();
    let reachable_out = run_conformance(&reachable_bad_path, 0);
    assert_eq!(
        error_code(&reachable_out),
        "invalid-request",
        "reachable object parse failure must not masquerade as corrupt-xref"
    );

    // 4. L-47 preserved: an unreachable signature dictionary is still detected
    //    even alongside another malformed unreachable object.
    let mut orphan_sig_objs = base_objects("");
    orphan_sig_objs.push((5, b"<< /Broken".to_vec()));
    orphan_sig_objs.push((
        6,
        b"<< /Type /Sig /ByteRange [0 10 20 30] /Contents <00> >>".to_vec(),
    ));
    fs::write(&orphan_sig_path, build_pdf(&orphan_sig_objs, 1, "")).unwrap();
    let facts = conformance_json(&orphan_sig_path, 0);
    assert_eq!(facts["isSigned"], true);
}

fn build_objstm_conformance_pdf(member_bodies: &[(u32, &[u8])], catalog_extra: &str) -> Vec<u8> {
    let mut header = Vec::new();
    let mut body = Vec::new();
    for (num, obj_bytes) in member_bodies {
        header.extend_from_slice(format!("{num} {} ", body.len()).as_bytes());
        body.extend_from_slice(obj_bytes);
        body.push(b'\n');
    }
    let first = header.len();
    let mut stm_data = header;
    stm_data.extend_from_slice(&body);
    // Trailing whitespace guarantees zlib shrinks the payload so lopdf::Stream::compress applies /FlateDecode.
    stm_data.extend_from_slice(&[b' '; 128]);
    let compressed = zlib_compress(&stm_data);

    let mut pdf = b"%PDF-1.5\n%\xf0\xf1\xf2\xf3\n".to_vec();
    let o1 = pdf.len();
    pdf.extend_from_slice(
        format!("1 0 obj\n<< /Type /Catalog /Pages 2 0 R {catalog_extra} >>\nendobj\n").as_bytes(),
    );
    let o2 = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let o3 = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << >> /MediaBox [0 0 200 200] >>\nendobj\n",
    );
    let o4 = pdf.len();
    pdf.extend_from_slice(
        format!(
            "4 0 obj\n<< /Type /ObjStm /N {} /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
            member_bodies.len(),
            compressed.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&compressed);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let max_member = member_bodies.iter().map(|(n, _)| *n).max().unwrap_or(4);
    let xref_obj_num = max_member + 1;
    let size = xref_obj_num + 1;
    let xref_pos = pdf.len();

    let mut xref_rows = Vec::new();
    let push_row = |rows: &mut Vec<u8>, kind: u8, f2: u32, f3: u16| {
        rows.push(kind);
        rows.extend_from_slice(&f2.to_be_bytes());
        rows.extend_from_slice(&f3.to_be_bytes());
    };
    push_row(&mut xref_rows, 0, 0, 65535);
    push_row(&mut xref_rows, 1, o1 as u32, 0);
    push_row(&mut xref_rows, 1, o2 as u32, 0);
    push_row(&mut xref_rows, 1, o3 as u32, 0);
    push_row(&mut xref_rows, 1, o4 as u32, 0);
    for num in 5..xref_obj_num {
        if let Some((slot, _)) = member_bodies
            .iter()
            .enumerate()
            .find(|(_, (n, _))| *n == num)
        {
            push_row(&mut xref_rows, 2, 4, slot as u16);
        } else {
            push_row(&mut xref_rows, 0, 0, 65535);
        }
    }
    push_row(&mut xref_rows, 1, xref_pos as u32, 0);

    pdf.extend_from_slice(
        format!(
            "{xref_obj_num} 0 obj\n<< /Type /XRef /Size {size} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
            xref_rows.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&xref_rows);
    pdf.extend_from_slice(
        format!("\nendstream\nendobj\nstartxref\n{xref_pos}\n%%EOF\n").as_bytes(),
    );
    pdf
}

#[test]
fn l48_compressed_member_unreachable_tolerated_reachable_fails_closed_and_orphan_sig_detected() {
    let orphan_bad = temp_path("compressed-orphan-bad", "pdf");
    let reachable_bad = temp_path("compressed-reachable-bad", "pdf");
    let _cleanup = Cleanup(vec![orphan_bad.clone(), reachable_bad.clone()]);

    // Member 5 is a malformed orphan; member 6 is a valid compressed orphan signature.
    fs::write(
        &orphan_bad,
        build_objstm_conformance_pdf(
            &[
                (5, b"<< /Broken"),
                (6, b"<< /Type /Sig /ByteRange [0 1 2 3] /Contents <00> >>"),
            ],
            "",
        ),
    )
    .unwrap();
    let facts = conformance_json(&orphan_bad, 0);
    let strict_out = run_conformance(&orphan_bad, 1);
    assert_eq!(
        facts["isSigned"],
        true,
        "facts={facts}, strict_stderr={}",
        String::from_utf8_lossy(&strict_out.error)
    );
    assert!(
        !strict_out.is_ok(),
        "StrictVerify must reject malformed compressed orphan"
    );

    // Member 5 is reachable from catalog `/ViewerPreferences 5 0 R` and malformed.
    fs::write(
        &reachable_bad,
        build_objstm_conformance_pdf(&[(5, b"<< /Broken")], "/ViewerPreferences 5 0 R"),
    )
    .unwrap();
    assert_eq!(
        error_code(&run_conformance(&reachable_bad, 0)),
        "invalid-request"
    );
}

#[test]
fn l51_encrypt_comment_is_not_encrypted_and_real_encrypted_controls_stay_authoritative() {
    let comment_path = temp_path("encrypt-comment", "pdf");
    let empty_pw_objstm = temp_path("encrypt-empty-pw-objstm", "pdf");
    let user_pw_objstm = temp_path("encrypt-user-pw-objstm", "pdf");
    let user_pw_direct = temp_path("encrypt-user-pw-direct", "pdf");
    let _cleanup = Cleanup(vec![
        comment_path.clone(),
        empty_pw_objstm.clone(),
        user_pw_objstm.clone(),
        user_pw_direct.clone(),
    ]);

    let mut objs = base_objects("");
    objs[3] = (
        4,
        b"<< /Length 36 >>\nstream\n% /Encrypt\n0 0 0 rg 10 10 30 40 re f\nendstream".to_vec(),
    );
    fs::write(&comment_path, build_pdf(&objs, 1, "")).unwrap();
    let comment_facts = conformance_json(&comment_path, 0);
    assert_eq!(comment_facts["isEncrypted"], false);
    assert_eq!(comment_facts["pdfaLevel"], Value::Null);

    let qpdf = external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf");
    let run_qpdf = |args: &[&str]| {
        let out = Command::new(&qpdf).args(args).output().unwrap();
        assert!(
            matches!(out.status.code(), Some(0 | 3)),
            "qpdf failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // Real empty-password encrypted PDF with object streams -> isEncrypted: true.
    run_qpdf(&[
        "--object-streams=generate",
        "--encrypt",
        "",
        "owner-secret",
        "256",
        "--",
        comment_path.to_str().unwrap(),
        empty_pw_objstm.to_str().unwrap(),
    ]);
    let empty_pw_facts = conformance_json(&empty_pw_objstm, 0);
    assert_eq!(empty_pw_facts["isEncrypted"], true);

    // Password-required encrypted PDF WITH object streams -> must fail closed
    // (cannot inspect compressed objects without password).
    run_qpdf(&[
        "--object-streams=generate",
        "--encrypt",
        "user-secret",
        "owner-secret",
        "256",
        "--",
        comment_path.to_str().unwrap(),
        user_pw_objstm.to_str().unwrap(),
    ]);
    let pw_objstm_out = run_conformance(&user_pw_objstm, 0);
    assert_eq!(error_code(&pw_objstm_out), "needs-password");

    // Password-required encrypted PDF WITHOUT object streams -> all direct objects
    // parsed, isEncrypted: true.
    run_qpdf(&[
        "--object-streams=disable",
        "--encrypt",
        "user-secret",
        "owner-secret",
        "256",
        "--",
        comment_path.to_str().unwrap(),
        user_pw_direct.to_str().unwrap(),
    ]);
    let direct_facts = conformance_json(&user_pw_direct, 0);
    assert_eq!(direct_facts["isEncrypted"], true);
}

#[test]
fn p3_01_catalog_needs_rendering_reads_by_range_across_xref_forms_and_empty_password_encryption() {
    let path = temp_path("needs-rendering", "pdf");
    let encrypted_path = temp_path("needs-rendering-empty-pw", "pdf");
    let _cleanup = Cleanup(vec![path.clone(), encrypted_path.clone()]);
    let xfa = "/AcroForm << /Fields [] /XFA (<xdp/>) >>";
    let needs_rendering = |pdf: Vec<u8>| {
        fs::write(&path, pdf).unwrap();
        let facts = conformance_json(&path, 0);
        assert_eq!(facts["hasXfa"], true, "{facts}");
        facts["needsRendering"].clone()
    };

    let classic = |catalog_extra: &str, extra_objects: &[(u32, &[u8])]| {
        let mut objects = base_objects(&format!("{xfa} {catalog_extra}"));
        objects.extend(extra_objects.iter().map(|(id, body)| (*id, body.to_vec())));
        build_pdf(&objects, 1, "")
    };
    assert_eq!(needs_rendering(classic("", &[])), false);
    assert_eq!(needs_rendering(classic("/NeedsRendering true", &[])), true);
    assert_eq!(
        needs_rendering(classic("/NeedsRendering false", &[])),
        false
    );
    assert_eq!(
        needs_rendering(classic("/NeedsRendering 5 0 R", &[(5, b"true")])),
        true
    );
    assert_eq!(
        needs_rendering(classic("/NeedsRendering 5 0 R", &[(5, b"false")])),
        false
    );
    assert_eq!(
        needs_rendering(classic("/NeedsRendering /Yes", &[])),
        Value::Null
    );
    assert_eq!(
        needs_rendering(classic("/NeedsRendering 9 0 R", &[])),
        Value::Null
    );

    // The indirect boolean is a compressed object-stream member behind a
    // cross-reference stream.
    assert_eq!(
        needs_rendering(build_objstm_conformance_pdf(
            &[(5, b"true")],
            &format!("{xfa} /NeedsRendering 5 0 R"),
        )),
        true
    );

    // Empty-password encryption with object streams reads the decrypted catalog.
    fs::write(&path, classic("/NeedsRendering true", &[])).unwrap();
    let qpdf = external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf");
    let out = Command::new(&qpdf)
        .args([
            "--object-streams=generate",
            "--encrypt",
            "",
            "owner-secret",
            "256",
            "--",
        ])
        .arg(&path)
        .arg(&encrypted_path)
        .output()
        .unwrap();
    assert!(
        matches!(out.status.code(), Some(0 | 3)),
        "qpdf failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let encrypted = conformance_json(&encrypted_path, 0);
    assert_eq!(encrypted["isEncrypted"], true);
    assert_eq!(encrypted["hasXfa"], true);
    assert_eq!(encrypted["needsRendering"], true);
    assert_eq!(encrypted["hasAcroFormFields"], false);
}

#[test]
fn opening_catalog_reads_the_reading_direction() {
    let path = temp_path("catalog-direction", "pdf");
    let _cleanup = Cleanup(vec![path.clone()]);
    let direction = |catalog_extra: &str, extra_objects: &[(u32, &[u8])]| {
        let mut objects = base_objects(catalog_extra);
        objects.extend(extra_objects.iter().map(|(id, body)| (*id, body.to_vec())));
        fs::write(&path, build_pdf(&objects, 1, "")).unwrap();
        let output = requests::run(Op::ReadOpeningCatalog, &[&path], None, 0, &[], b"");
        assert!(output.is_ok());
        serde_json::from_slice::<Value>(&output.data).unwrap()["rightToLeft"].clone()
    };
    assert_eq!(
        direction("/ViewerPreferences << /Direction /R2L >>", &[]),
        true
    );
    assert_eq!(
        direction(
            "/ViewerPreferences 5 0 R",
            &[(5, b"<< /Direction 6 0 R >>"), (6, b"/R2L")]
        ),
        true
    );
    for other in [
        "",
        "/ViewerPreferences << >>",
        "/ViewerPreferences << /Direction /L2R >>",
        "/ViewerPreferences << /Direction (R2L) >>",
        "/ViewerPreferences 9 0 R",
        "/ViewerPreferences 7",
    ] {
        assert_eq!(direction(other, &[]), Value::Null, "{other}");
    }
}

#[test]
fn catalog_read_classifies_xfa_forms_as_stable_does() {
    let path = temp_path("catalog-xfa", "pdf");
    let _cleanup = Cleanup(vec![path.clone()]);
    let form = |catalog_extra: &str, extra_objects: &[(u32, &[u8])]| {
        let mut objects = base_objects(catalog_extra);
        objects.extend(extra_objects.iter().map(|(id, body)| (*id, body.to_vec())));
        fs::write(&path, build_pdf(&objects, 1, "")).unwrap();
        let output = requests::run(Op::ReadCatalog, &[&path], None, 0, &[], b"");
        assert!(output.is_ok());
        serde_json::from_slice::<Value>(&output.data).unwrap()["xfaForm"].clone()
    };
    assert_eq!(form("", &[]), Value::Null);
    assert_eq!(form("/AcroForm << /Fields [] >>", &[]), Value::Null);
    assert_eq!(form("/AcroForm << /XFA (<xdp/>) >>", &[]), "pure");
    assert_eq!(
        form("/AcroForm << /Fields [] /XFA (<xdp/>) >>", &[]),
        "pure"
    );
    let field: &[u8] = b"<< /FT /Tx /T (a) >>";
    assert_eq!(
        form(
            "/AcroForm 5 0 R",
            &[
                (5, b"<< /Fields 6 0 R /XFA 7 0 R >>"),
                (6, b"[8 0 R]"),
                (7, b"<< /Length 6 >>\nstream\n<xdp/>\nendstream"),
                (8, field),
            ]
        ),
        "hybrid"
    );
    assert_eq!(
        form(
            "/NeedsRendering 6 0 R /AcroForm << /Fields [5 0 R] /XFA (<xdp/>) >>",
            &[(5, field), (6, b"true")]
        ),
        "pure"
    );
    // A signature-only field graph is followed to its leaves.
    assert_eq!(
        form(
            "/AcroForm << /SigFlags 1 /Fields [5 0 R] /XFA (<xdp/>) >>",
            &[
                (5, b"<< /FT /Sig /Kids [6 0 R] >>"),
                (6, b"<< /Parent 5 0 R /Rect [0 0 0 0] >>")
            ]
        ),
        "pure"
    );
}

#[test]
fn p3_02_acro_form_fields_reads_by_range_across_xref_forms_and_empty_password_encryption() {
    let path = temp_path("acro-form-fields", "pdf");
    let encrypted_path = temp_path("acro-form-fields-empty-pw", "pdf");
    let _cleanup = Cleanup(vec![path.clone(), encrypted_path.clone()]);

    let fields_fact = |pdf: Vec<u8>| {
        fs::write(&path, pdf).unwrap();
        conformance_json(&path, 0)["hasAcroFormFields"].clone()
    };

    // Compressed object-stream indirect /Fields with nested /Kids inheriting /FT /Sig.
    assert_eq!(
        fields_fact(build_objstm_conformance_pdf(
            &[
                (5, b"[ 6 0 R ]"),
                (6, b"<< /FT /Sig /Kids [ 7 0 R ] >>"),
                (7, b"<< /Parent 6 0 R /Rect [ 0 0 0 0 ] >>"),
            ],
            "/AcroForm << /XFA (<xdp/>) /SigFlags 1 /Fields 5 0 R >>",
        )),
        false
    );

    // Compressed object-stream indirect /Fields with interactive text field.
    let hybrid_pdf = build_objstm_conformance_pdf(
        &[(5, b"[ 6 0 R ]"), (6, b"<< /FT /Tx /T (Name) >>")],
        "/AcroForm << /XFA (<xdp/>) /Fields 5 0 R >>",
    );
    assert_eq!(fields_fact(hybrid_pdf.clone()), true);

    // Empty-password encryption with object streams preserves hasAcroFormFields.
    fs::write(&path, hybrid_pdf).unwrap();
    let qpdf = external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf");
    let out = Command::new(&qpdf)
        .args([
            "--object-streams=generate",
            "--encrypt",
            "",
            "owner-secret",
            "256",
            "--",
        ])
        .arg(&path)
        .arg(&encrypted_path)
        .output()
        .unwrap();
    assert!(
        matches!(out.status.code(), Some(0 | 3)),
        "qpdf failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let encrypted = conformance_json(&encrypted_path, 0);
    assert_eq!(encrypted["isEncrypted"], true);
    assert_eq!(encrypted["hasXfa"], true);
    assert_eq!(encrypted["hasAcroFormFields"], true);
}
