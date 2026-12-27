use super::*;

fn build_classic_pdf(objects: &[&[u8]], root: usize, extra_trailer: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = vec![0usize];
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root} 0 R {extra_trailer}>>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn build_incremental_pdf(
    base: &[u8],
    updated_obj: (usize, &[u8]),
    total_objects: usize,
) -> Vec<u8> {
    let prev_marker = b"startxref\n";
    let at = base
        .windows(prev_marker.len())
        .rposition(|w| w == prev_marker)
        .unwrap();
    let prev_xref: usize = std::str::from_utf8(&base[at + prev_marker.len()..])
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut out = base.to_vec();
    let obj_off = out.len();
    out.extend_from_slice(format!("{} 0 obj\n", updated_obj.0).as_bytes());
    out.extend_from_slice(updated_obj.1);
    out.extend_from_slice(b"\nendobj\n");
    let new_xref = out.len();
    out.extend_from_slice(
            format!(
                "xref\n{} 1\n{obj_off:010} 00000 n \ntrailer\n<< /Size {} /Root 1 0 R /Prev {prev_xref} >>\nstartxref\n{new_xref}\n%%EOF\n",
                updated_obj.0,
                total_objects + 1
            )
            .as_bytes(),
        );
    out
}

#[test]
fn declared_print_standard_would_shrink_but_must_keep_pdf_13() {
    let dead = format!("<< /Note ({}) >>", "unused".repeat(500));
    let mut pdf = build_classic_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R /OutputIntents [5 0 R] >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /TrimBox [0 0 612 792] >>",
                b"<< /GTS_PDFXVersion (PDF/X-1:2001) /GTS_PDFXConformance (PDF/X-1a:2001) /Trapped /False >>",
                b"<< /Type /OutputIntent /S /GTS_PDFX /OutputConditionIdentifier (CGATS TR 001) >>",
                dead.as_bytes(),
            ],
            1,
            "/Info 4 0 R ",
        );
    pdf[7] = b'3';
    let mut ordinary = Vec::new();
    execute(&Operation::LosslessRewrite, &[&pdf], &mut ordinary).unwrap();
    assert!(ordinary.len() < pdf.len());
    assert!(ordinary.starts_with(b"%PDF-") && ordinary[..8] >= b"%PDF-1.5"[..]);
    let mut strict = Vec::new();
    assert!(execute(&Operation::StrictLosslessRewrite, &[&pdf], &mut strict).is_err());
    assert!(strict.is_empty());
}

#[test]
fn declared_or_unreadable_identification_refuses_strict_rewrite() {
    let allowed = |catalog: &str, info: &str, xmp: &str| {
        let pdf = build_classic_pdf(
            &[
                format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>").as_bytes(),
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
                info.as_bytes(),
                format!(
                    "<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n{xmp}\nendstream",
                    xmp.len()
                )
                .as_bytes(),
            ],
            1,
            "/Info 4 0 R ",
        );
        execute(&Operation::StrictLosslessRewrite, &[&pdf], &mut Vec::new()).is_ok()
    };
    for key in [
        "/AcroForm << /Fields [] >>",
        "/AcroForm 42",
        "/Perms << >>",
        "/OutputIntents []",
    ] {
        assert!(!allowed(key, "<<>>", ""), "{key}");
    }
    assert!(!allowed("", "<< /GTS_PDFXVersion (PDF/X-1a:2001) >>", ""));
    assert!(!allowed("", "42", ""));
    assert!(!allowed("/Metadata 4 0 R", "<<>>", ""));
    let metadata = "/Metadata 5 0 R";
    assert!(!allowed(metadata, "<<>>", "<broken"));
    for ns in [
        "http://www.aiim.org/pdfa/ns/id/",
        "http://www.npes.org/pdfx/ns/id/",
        "http://www.aiim.org/pdfe/ns/id/",
        "http://www.npes.org/pdfvt/ns/id/",
        "http://www.aiim.org/pdfu&#97;/ns/id/",
        "http://ns.adobe.com/pdfx/1.3/",
    ] {
        let xml = format!(r#"<x xmlns:claim="{ns}" claim:part="1"/>"#);
        assert!(!allowed(metadata, "<<>>", &xml), "{ns}");
    }
    assert!(allowed(
        metadata,
        "<< /Title (Book) >>",
        r#"<x xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Book</dc:title></x>"#
    ));
}

#[test]
fn strict_rewrite_preserve_private_trailer_keys_reals_and_streams() {
    let stream_payload = b"q 1 0 0 1 10 20 cm 0 0 50 50 re f Q\n";
    let dead = format!("<< /Note ({}) >>", "orphan-".repeat(200));
    let pdf = build_classic_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0.0 0.0 612.0 792.0] /Contents 4 0 R >>",
                format!(
                    "<< /Length 6 0 R /VendorStreamTag (ok) >>\nstream\n{}\nendstream",
                    std::str::from_utf8(stream_payload).unwrap()
                )
                .as_bytes(),
                b"<< /VendorKey (keep-me) /Ratio 0.1234567890123 /Hex <68656c6c6f> >>",
                format!("{}", stream_payload.len()).as_bytes(),
                dead.as_bytes(),
            ],
            1,
            "/VendorTag (direct trailer >> startxref value) /VendorReal 0.9876543210987 /VendorObj 5 0 R ",
        );

    {
        let op = Operation::StrictLosslessRewrite;
        let mut out = Vec::new();
        let report = execute(&op, &[pdf.as_slice()], &mut out).unwrap();
        assert_eq!(report.page_count, 1);
        assert!(report.warnings.is_empty());
        assert!(!report.pages_missing);
        assert!(out.len() < pdf.len(), "{op:?} should shrink dead objects");

        // Strict equivalence verification must prove full graph + trailer + stream parity.
        let verified = execute(
            &Operation::VerifyLosslessEquivalence,
            &[pdf.as_slice(), out.as_slice()],
            &mut io::sink(),
        )
        .expect("rewritten output must pass strict lossless equivalence verification");
        assert_eq!(verified.page_count, 1);
        assert!(verified.warnings.is_empty());

        // Rewriting the already-modern XRef-stream output must also preserve private keys.
        let mut round2 = Vec::new();
        execute(
            &Operation::StrictLosslessRewrite,
            &[out.as_slice()],
            &mut round2,
        )
        .unwrap();
        execute(
            &Operation::VerifyLosslessEquivalence,
            &[pdf.as_slice(), round2.as_slice()],
            &mut io::sink(),
        )
        .expect("XRef-stream trailer private keys must survive a second strict rewrite");
    }
}

#[test]
fn strict_rewrite_refuses_ambiguous_trailers_and_unresolved_references() {
    for entry in ["/Index (private)", "/Vendor 42 0 R"] {
        let pdf = build_classic_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            ],
            1,
            entry,
        );
        let mut out = Vec::new();
        let result = execute(
            &Operation::StrictLosslessRewrite,
            &[pdf.as_slice()],
            &mut out,
        );
        if result.is_ok() {
            assert!(
                execute(
                    &Operation::VerifyLosslessEquivalence,
                    &[pdf.as_slice(), out.as_slice()],
                    &mut io::sink(),
                )
                .is_err(),
                "must decline unproved trailer {entry}"
            );
        }
    }
}

#[test]
fn strict_rewrite_refuses_damaged_xref_incremental_history_and_header_prefix() {
    let sound = build_classic_pdf(
        &[
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
            b"<< /Length 0 >>\nstream\n\nendstream",
        ],
        1,
        "",
    );

    // 1. Damaged startxref must fail strictly without recovery fallback.
    let marker = b"startxref\n";
    let at = sound
        .windows(marker.len())
        .rposition(|w| w == marker)
        .unwrap();
    let mut damaged = sound[..at].to_vec();
    damaged.extend_from_slice(b"startxref\n7\n%%EOF\n");
    let mut out = Vec::new();
    let err = execute(
        &Operation::StrictLosslessRewrite,
        &[damaged.as_slice()],
        &mut out,
    );
    assert!(
        err.is_err(),
        "damaged xref must not silently fall back to recovery, got {err:?}"
    );
    assert!(out.is_empty());

    // 2. Multi-section incremental update (/Prev) must be refused so older revisions are never stripped.
    let incremental = build_incremental_pdf(
        &sound,
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Rotate 90 >>",
        ),
        4,
    );
    let mut out = Vec::new();
    assert!(
        execute(
            &Operation::StrictLosslessRewrite,
            &[incremental.as_slice()],
            &mut out,
        )
        .is_err(),
        "incremental PDF with /Prev history must be refused by strict lossless rewrite"
    );

    // 3. Leading bytes before %PDF- header must be refused.
    let mut prefixed = b"junk-prefix\n".to_vec();
    prefixed.extend_from_slice(&sound);
    let mut out = Vec::new();
    assert!(
        execute(
            &Operation::StrictLosslessRewrite,
            &[prefixed.as_slice()],
            &mut out,
        )
        .is_err(),
        "PDF with leading junk bytes before header must be refused"
    );
}

#[test]
fn verify_rejects_missing_trailer_keys_changed_streams_and_rounded_reals() {
    let pdf = |tag: &str, height: u8, ratio: &str| {
        build_classic_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
                format!("<< /Length 15 >>\nstream\n0 0 10 {height} re f\n\nendstream").as_bytes(),
                format!("<< /Ratio {ratio} >>").as_bytes(),
            ],
            1,
            &format!("{tag} /VendorObj 5 0 R "),
        )
    };
    let tag = "/VendorTag (keep)";
    let ratio = "0.1234567890123";
    let source = pdf(tag, 10, ratio);
    let check = |candidate: &[u8]| {
        execute(
            &Operation::VerifyLosslessEquivalence,
            &[&source, candidate],
            &mut io::sink(),
        )
    };
    check(&source).unwrap();
    assert!(check(&pdf("", 10, ratio)).is_err());
    assert!(check(&pdf(tag, 11, ratio)).is_err());
    assert!(check(&pdf(tag, 10, "0.12345679")).is_err());
}
