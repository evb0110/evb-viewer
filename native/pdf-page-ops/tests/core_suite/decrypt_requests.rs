use super::external_tool;
use super::requests::{self, Op, Reply};

use lopdf::{
    dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, StringFormat,
};
use serde_json::Value;
use std::{
    env,
    fs::{read, remove_file, write},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

const USER_PASSWORD: &str = "s3cret-value";

fn path(label: &str, extension: &str) -> PathBuf {
    // Tests run in parallel threads and the clock can repeat a value, so a
    // per-process sequence keeps two paths with the same label apart.
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    env::temp_dir().join(format!(
        "evb-pdf-page-ops-decrypt-{label}-{}-{nonce}-{sequence}.{extension}",
        std::process::id()
    ))
}

fn run_decrypt(input: &Path, output: &Path, password: Option<&str>) -> Reply {
    requests::run(
        Op::DecryptFile,
        &[input],
        Some(output),
        0,
        &[],
        password.unwrap_or_default().as_bytes(),
    )
}

fn run_append_mutations(input: &Path, output: &Path, mutations: &Path) -> Reply {
    requests::mutations(input, output, mutations, "D:20260809120000Z", None)
}

/// Builds the R3 (RC4, 128-bit) fixture the same way the unit tests do: an
/// in-process lopdf document encrypted with the standard security handler.
fn rc4_r3_fixture(user_password: &str) -> Vec<u8> {
    let mut document = Document::with_version("1.5");
    document.trailer.set(
        "ID",
        Object::Array(vec![
            Object::String((1u8..=16).collect(), StringFormat::Literal),
            Object::String(((1..=16u8).rev()).collect(), StringFormat::Literal),
        ]),
    );
    let pages_id = document.new_object_id();
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    let encryption_state = EncryptionState::try_from(EncryptionVersion::V2 {
        document: &document,
        owner_password: "owner-secret",
        user_password,
        key_length: 128,
        permissions: Permissions::all(),
    })
    .unwrap();
    document.encrypt(&encryption_state).unwrap();
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

fn plaintext_fixture() -> Vec<u8> {
    let mut document = Document::with_version("1.5");
    let pages_id = document.new_object_id();
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

/// An unencrypted file whose cross-reference stream (object 5) gives its
/// /Length as `6 0 R`. Object 6 is defined by an earlier classic table, so the
/// length is reachable only through the revision chain.
fn indirect_xref_length_fixture() -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents 4 0 R >>",
        "<< /Length 0 >>\nstream\n\nendstream",
    ];
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let length = bytes.len();
    bytes.extend(b"6 0 obj\n7\nendobj\n");
    let classic = bytes.len();
    bytes.extend(b"xref\n0 7\n0000000000 65535 f \n");
    for offset in offsets {
        bytes.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend(format!("0000000000 65535 f \n{length:010} 00000 n \n").as_bytes());
    bytes.extend(b"trailer\n<< /Size 7 /Root 1 0 R >>\n");
    let stream = bytes.len();
    // One W [1 4 2] entry: object 5 is in use at the stream's own offset.
    let mut entry = vec![1];
    entry.extend((stream as u32).to_be_bytes());
    entry.extend([0, 0]);
    bytes.extend(format!("5 0 obj\n<< /Type /XRef /Size 7 /Index [5 1] /W [1 4 2] /Root 1 0 R /Prev {classic} /Length 6 0 R >>\nstream\n").as_bytes());
    bytes.extend(entry);
    bytes.extend(format!("\nendstream\nendobj\nstartxref\n{stream}\n%%EOF\n").as_bytes());
    bytes
}

fn error_envelope(output: &Reply) -> Value {
    assert!(!output.is_ok());
    let stderr = String::from_utf8_lossy(&output.error);
    serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("invalid native error envelope ({error}): {stderr}"))
}

#[test]
fn decrypt_reports_needs_password_when_no_password_is_supplied() {
    let input = path("needs-password-input", "pdf");
    let output = path("needs-password-output", "pdf");
    write(&input, rc4_r3_fixture(USER_PASSWORD)).unwrap();

    let result = run_decrypt(&input, &output, None);

    let envelope = error_envelope(&result);
    assert_eq!(envelope["code"], "needs-password");
    assert!(
        !output.exists(),
        "a failed decrypt must not create the working copy"
    );

    let _ = remove_file(&input);
}

#[test]
fn decrypt_with_the_correct_password_writes_a_plaintext_rewrite() {
    let input = path("correct-input", "pdf");
    let output = path("correct-output", "pdf");

    write(&input, rc4_r3_fixture(USER_PASSWORD)).unwrap();

    let result = run_decrypt(&input, &output, Some(USER_PASSWORD));

    assert!(
        result.is_ok(),
        "decrypt failed: {}",
        String::from_utf8_lossy(&result.error)
    );
    let document =
        Document::load_mem(&read(&output).unwrap()).expect("reload decrypted working copy");
    assert!(!document.was_encrypted());
    assert!(!document.is_encrypted());
    let outcome: Value = serde_json::from_slice(&result.data).expect("parse decrypt outcome");
    assert_eq!(outcome["outcome"], "rewritten");
    assert_eq!(outcome["wasEncrypted"], true);
    assert_eq!(outcome["revision"], 3);

    for file in [input, output] {
        let _ = remove_file(file);
    }
}

#[test]
fn decrypt_reports_needs_password_for_a_wrong_password_without_touching_the_output() {
    let input = path("wrong-input", "pdf");
    let output = path("wrong-output", "pdf");

    write(&input, rc4_r3_fixture(USER_PASSWORD)).unwrap();
    write(&output, b"sentinel-working-copy").unwrap();

    let result = run_decrypt(&input, &output, Some("not-the-password"));

    let envelope = error_envelope(&result);
    assert_eq!(envelope["code"], "needs-password");
    assert_eq!(read(&output).unwrap(), b"sentinel-working-copy");

    for file in [input, output] {
        let _ = remove_file(file);
    }
}

#[test]
fn decrypt_never_echoes_the_password_in_the_reply() {
    let input = path("echo-input", "pdf");
    let output = path("echo-output", "pdf");

    write(&input, rc4_r3_fixture(USER_PASSWORD)).unwrap();

    let failing = run_decrypt(&input, &output, Some("s3cret-value-wrong"));
    let succeeding = run_decrypt(&input, &output, Some(USER_PASSWORD));

    assert_eq!(error_envelope(&failing)["code"], "needs-password");
    assert!(succeeding.is_ok());
    for result in [failing, succeeding] {
        let data = String::from_utf8_lossy(&result.data);
        let error = String::from_utf8_lossy(&result.error);
        assert!(!data.contains(USER_PASSWORD));
        assert!(!error.contains(USER_PASSWORD));
    }

    for file in [input, output] {
        let _ = remove_file(file);
    }
}

#[test]
fn decrypt_opens_an_unencrypted_file_without_writing_output() {
    let input = path("plain-input", "pdf");
    let output = path("plain-output", "pdf");
    write(&input, plaintext_fixture()).unwrap();

    let result = run_decrypt(&input, &output, None);

    assert!(
        result.is_ok(),
        "decrypt failed: {}",
        String::from_utf8_lossy(&result.error)
    );
    assert!(
        !output.exists(),
        "an unprotected file must not be reserialized"
    );
    let outcome: Value = serde_json::from_slice(&result.data).expect("parse decrypt outcome");
    assert_eq!(outcome["outcome"], "opened");
    assert_eq!(outcome["wasEncrypted"], false);

    let _ = remove_file(&input);
}

#[test]
fn decrypt_opens_an_xref_stream_whose_length_an_earlier_section_defines() {
    let input = path("indirect-length-input", "pdf");
    let output = path("indirect-length-output", "pdf");
    write(&input, indirect_xref_length_fixture()).unwrap();

    let result = run_decrypt(&input, &output, None);

    assert!(
        result.is_ok(),
        "decrypt failed: {}",
        String::from_utf8_lossy(&result.error)
    );
    assert!(
        !output.exists(),
        "an unprotected file must not be reserialized"
    );
    let outcome: Value = serde_json::from_slice(&result.data).expect("parse decrypt outcome");
    assert_eq!(outcome["outcome"], "opened");

    let _ = remove_file(&input);
}

#[test]
fn save_mutations_append_refuses_an_empty_password_encrypted_base() {
    let input = path("append-input", "pdf");
    let output = path("append-output", "pdf");
    let mutations = path("append-mutations", "json");
    write(&input, rc4_r3_fixture("")).unwrap();
    write(
        &mutations,
        // The CLI requires at least one real mutation before it loads the PDF,
        // so the guard probe carries a minimal free-text note.
        r#"{"freeTextNotes":[{"pageIndex":0,"stableKey":"guard-probe","text":"probe","markerRect":{"left":0.1,"top":0.1,"width":0.2,"height":0.2}}]}"#,
    )
    .unwrap();

    let result = run_append_mutations(&input, &output, &mutations);

    let envelope = error_envelope(&result);
    assert_eq!(envelope["code"], "encrypted");

    let _ = remove_file(&input);
    let _ = remove_file(&mutations);
}

#[test]
fn visibility_refuses_encrypted_bytes() {
    let input = path("visibility-encrypted", "pdf");
    let pages = path("visibility-pages", "txt");
    write(&pages, "1\n").unwrap();
    for password in ["", USER_PASSWORD] {
        write(&input, rc4_r3_fixture(password)).unwrap();
        let result = requests::run(
            Op::OcrTextVisibility,
            &[&input],
            None,
            0,
            &requests::pages(&pages),
            b"",
        );
        let expected = if password.is_empty() {
            "encrypted"
        } else {
            "needs-password"
        };
        assert_eq!(error_envelope(&result)["code"], expected);
        assert!(result.data.is_empty());
    }
    let _ = remove_file(input);
    let _ = remove_file(pages);
}

#[test]
fn decrypt_rejects_direct_xref_length_overrun_in_every_key_order() {
    use std::io::{Seek, SeekFrom};
    for tail in ["", " /Root 1 0 R", " /Custom 123", " /Custom true"] {
        let input = path("length-order-input", "pdf");
        let output = path("length-order-output", "pdf");
        let offset = 513 * 1024 * 1024;
        let mut file = std::fs::File::create(&input).unwrap();
        file.write_all(b"%PDF-1.7\n").unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(format!("1 0 obj << /Type /XRef /Size 1 /W [1 1 1] /Length 999999999{tail} >>\nstream\nx\nstartxref\n{offset}\n%%EOF\n").as_bytes()).unwrap();
        drop(file);
        let result = run_decrypt(&input, &output, None);
        assert!(!result.is_ok(), "overrun with {tail} admitted");
        assert!(String::from_utf8_lossy(&result.error).contains("corrupt-xref"));
        let _ = remove_file(input);
        let _ = remove_file(&output);
    }
}

#[test]
fn decrypt_opens_hybrid_xref_with_a_shared_predecessor() {
    let input = path("hybrid-shared-prev", "pdf");
    let output = path("hybrid-shared-prev-output", "pdf");
    let mut bytes = plaintext_fixture();
    let text = String::from_utf8_lossy(&bytes);
    let previous = text
        .rsplit_once("startxref\n")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let root = Document::load_mem(&bytes)
        .unwrap()
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap()
        .0;
    let stream = bytes.len();
    bytes.extend(format!("5 0 obj << /Type /XRef /Size 6 /Index [5 1] /W [1 4 2] /Root {root} 0 R /Prev {previous} /Length 7 >>\nstream\n").as_bytes());
    bytes.push(1);
    bytes.extend((stream as u32).to_be_bytes());
    bytes.extend(0_u16.to_be_bytes());
    bytes.extend(b"\nendstream\nendobj\n");
    let classic = bytes.len();
    bytes.extend(format!("xref\n5 1\n{stream:010} 00000 n \ntrailer << /Size 6 /Root {root} 0 R /XRefStm {stream} /Prev {previous} >>\nstartxref\n{classic}\n%%EOF\n").as_bytes());
    write(&input, &bytes).unwrap();
    let result = run_decrypt(&input, &output, None);
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    assert_eq!(read(&input).unwrap(), bytes);
    assert!(!output.exists());
    let _ = remove_file(input);
    let _ = remove_file(&output);
}

fn page_engine_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/page-engine")
        .join(name)
}

fn qpdf_path() -> PathBuf {
    external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf")
}

fn assert_qpdf_check_exit_zero(pdf: &Path, label: &str) {
    let check = Command::new(qpdf_path())
        .arg("--check")
        .arg(pdf)
        .output()
        .unwrap();
    assert_eq!(
        check.status.code(),
        Some(0),
        "{label}: qpdf --check failed ({:?}):\nstdout: {}\nstderr: {}",
        check.status.code(),
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn decrypt_aes_strf_identity_matches_qpdf_strings_byte_for_byte() {
    let input = page_engine_fixture("aes-strf-identity.pdf");
    let evb_output = path("aes-strf-identity-evb", "pdf");
    let qpdf_output = path("aes-strf-identity-qpdf", "pdf");

    let result = run_decrypt(&input, &evb_output, Some("reader"));
    assert!(
        result.is_ok(),
        "decrypt failed: {}",
        String::from_utf8_lossy(&result.error)
    );
    assert_qpdf_check_exit_zero(&evb_output, "aes-strf-identity");

    let qpdf_decrypt = Command::new(qpdf_path())
        .args(["--decrypt", "--password=reader"])
        .arg(&input)
        .arg(&qpdf_output)
        .output()
        .unwrap();
    assert!(
        qpdf_decrypt.status.success(),
        "qpdf --decrypt failed: {}",
        String::from_utf8_lossy(&qpdf_decrypt.stderr)
    );

    let evb_doc = Document::load(&evb_output).unwrap();
    let qpdf_doc = Document::load(&qpdf_output).unwrap();
    let evb_lang = evb_doc
        .catalog()
        .unwrap()
        .get(b"Lang")
        .unwrap()
        .as_str()
        .unwrap();
    let qpdf_lang = qpdf_doc
        .catalog()
        .unwrap()
        .get(b"Lang")
        .unwrap()
        .as_str()
        .unwrap();
    assert_eq!(evb_lang, b"en-US");
    assert_eq!(evb_lang, qpdf_lang);

    for file in [evb_output, qpdf_output] {
        let _ = remove_file(file);
    }
}

#[test]
fn decrypt_refuses_aes_eff_identity_with_unsupported_filter_and_no_output() {
    let input = page_engine_fixture("aes-eff-identity.pdf");
    let output = path("aes-eff-identity-out", "pdf");

    let result = run_decrypt(&input, &output, Some("reader"));
    let envelope = error_envelope(&result);
    assert_eq!(envelope["code"], "unsupported-filter");
    assert!(!output.exists());
}

#[test]
fn decrypt_accepts_aes_crypt_named_and_refuses_crypt_chain_and_default() {
    let named_input = page_engine_fixture("aes-crypt-named.pdf");
    let evb_output = path("aes-crypt-named-evb", "pdf");
    let qpdf_output = path("aes-crypt-named-qpdf", "pdf");

    let result = run_decrypt(&named_input, &evb_output, Some("reader"));
    assert!(
        result.is_ok(),
        "aes-crypt-named failed: {}",
        String::from_utf8_lossy(&result.error)
    );
    assert_qpdf_check_exit_zero(&evb_output, "aes-crypt-named");

    let qpdf_decrypt = Command::new(qpdf_path())
        .args(["--decrypt", "--password=reader"])
        .arg(&named_input)
        .arg(&qpdf_output)
        .output()
        .unwrap();
    assert!(
        qpdf_decrypt.status.success(),
        "qpdf --decrypt failed: {}",
        String::from_utf8_lossy(&qpdf_decrypt.stderr)
    );

    let evb_doc = Document::load(&evb_output).unwrap();
    let qpdf_doc = Document::load(&qpdf_output).unwrap();
    let evb_page = *evb_doc.get_pages().get(&1).unwrap();
    let qpdf_page = *qpdf_doc.get_pages().get(&1).unwrap();
    let evb_content = evb_doc.get_page_content(evb_page);
    let qpdf_content = qpdf_doc.get_page_content(qpdf_page);
    assert_eq!(evb_content, qpdf_content);

    for refused_fixture in ["aes-crypt-chain.pdf", "aes-crypt-default.pdf"] {
        let input = page_engine_fixture(refused_fixture);
        let output = path(&format!("{refused_fixture}-out"), "pdf");
        let result = run_decrypt(&input, &output, Some("reader"));
        let envelope = error_envelope(&result);
        assert_eq!(
            envelope["code"], "unsupported-filter",
            "{refused_fixture}: {envelope}"
        );
        assert!(!output.exists(), "{refused_fixture} wrote output");
    }

    for file in [evb_output, qpdf_output] {
        let _ = remove_file(file);
    }
}

#[test]
fn decrypt_outputs_pass_qpdf_check_exit_zero_for_classic_and_xref_stream_inputs() {
    for (label, xref_type) in [
        ("classic", lopdf::xref::XrefType::CrossReferenceTable),
        ("xref-stream", lopdf::xref::XrefType::CrossReferenceStream),
    ] {
        let mut document = Document::with_version("1.5");
        document.reference_table.cross_reference_type = xref_type;
        document.trailer.set(
            "ID",
            Object::Array(vec![
                Object::String((1u8..=16).collect(), StringFormat::Literal),
                Object::String((1u8..=16).rev().collect(), StringFormat::Literal),
            ]),
        );
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Resources" => dictionary! {},
        });
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let encryption_state = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &document,
            owner_password: "owner-secret",
            user_password: USER_PASSWORD,
            key_length: 128,
            permissions: Permissions::all(),
        })
        .unwrap();
        document.encrypt(&encryption_state).unwrap();
        let mut encrypted = Vec::new();
        document.save_to(&mut encrypted).unwrap();

        let input = path(&format!("l79-{label}-input"), "pdf");
        let output = path(&format!("l79-{label}-output"), "pdf");

        write(&input, encrypted).unwrap();

        let result = run_decrypt(&input, &output, Some(USER_PASSWORD));
        assert!(
            result.is_ok(),
            "{label} decrypt failed: {}",
            String::from_utf8_lossy(&result.error)
        );
        assert_qpdf_check_exit_zero(&output, label);

        for file in [input, output] {
            let _ = remove_file(file);
        }
    }
}

#[test]
fn decode_parms_array_fixtures_run_page_ops_and_print_layout_matches_qpdf() {
    let instructions = path("decode-parms-split-instructions", "json");
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":1,"height":1}}]}]}"#,
    )
    .unwrap();

    for fixture_name in [
        "xref-png-array.pdf",
        "xref-chain-png.pdf",
        "obj-png-array.pdf",
        "obj-chain-png.pdf",
        "content-png-array.pdf",
    ] {
        let input = page_engine_fixture(fixture_name);
        let admission = requests::run(Op::AppendAdmission, &[&input], None, 1, &[], b"");
        assert!(
            admission.is_ok(),
            "{fixture_name} append-admission failed: {}",
            String::from_utf8_lossy(&admission.error)
        );
        let verdict: Value = serde_json::from_slice(&admission.data).unwrap();
        assert_eq!(verdict["verdict"], "appendable", "{fixture_name}");

        let geometry = requests::run(Op::GetPageGeometry, &[&input], None, 0, &[1], b"");
        assert!(
            geometry.is_ok(),
            "{fixture_name} page-geometry failed: {}",
            String::from_utf8_lossy(&geometry.error)
        );

        let split_out = path(&format!("{fixture_name}-split"), "pdf");
        let split = requests::run(
            Op::SplitPagesFile,
            &[&input],
            Some(&split_out),
            0,
            &[],
            &requests::payload(&instructions),
        );
        assert!(
            split.is_ok(),
            "{fixture_name} split-pages failed: {}",
            String::from_utf8_lossy(&split.error)
        );
        assert_qpdf_check_exit_zero(&split_out, &format!("{fixture_name} split"));

        let print_out = path(&format!("{fixture_name}-print"), "pdf");
        let print = requests::run(
            Op::PrintLayoutFile,
            &[&input],
            Some(&print_out),
            0,
            &[],
            format!("{} {}", "facing", "portrait").as_bytes(),
        );
        assert!(
            print.is_ok(),
            "{fixture_name} print-layout failed: {}",
            String::from_utf8_lossy(&print.error)
        );
        assert_qpdf_check_exit_zero(&print_out, &format!("{fixture_name} print-layout"));

        if fixture_name == "content-png-array.pdf" {
            // Compare composed-print form stream content bytes against qpdf's
            // filtered stream data for the source content stream (object 4).
            let qpdf_stream = Command::new(qpdf_path())
                .args(["--show-object=4", "--filtered-stream-data"])
                .arg(&input)
                .output()
                .unwrap();
            assert!(
                qpdf_stream.status.success(),
                "qpdf --filtered-stream-data failed: {}",
                String::from_utf8_lossy(&qpdf_stream.stderr)
            );
            let composed = Document::load(&print_out).unwrap();
            let form_stream = composed
                .objects
                .values()
                .find_map(|object| match object {
                    Object::Stream(stream)
                        if stream
                            .dict
                            .get(b"Subtype")
                            .and_then(Object::as_name)
                            .is_ok_and(|name| name == b"Form") =>
                    {
                        Some(stream)
                    }
                    _ => None,
                })
                .expect("composed print output must embed page 1 as a Form XObject");
            let form_bytes = form_stream.decompressed_content().unwrap();
            // `embed_page_as_form` wraps the decoded page content in `q\n...\nQ\n`.
            let inner = form_bytes
                .strip_prefix(b"q\n")
                .and_then(|rest| rest.strip_suffix(b"\nQ\n"))
                .unwrap_or_else(|| {
                    panic!(
                        "unexpected form wrapper: {:?}",
                        String::from_utf8_lossy(&form_bytes)
                    )
                });
            assert_eq!(inner, qpdf_stream.stdout.as_slice());
        }

        let _ = remove_file(split_out);
        let _ = remove_file(print_out);
    }

    let _ = remove_file(instructions);
}
