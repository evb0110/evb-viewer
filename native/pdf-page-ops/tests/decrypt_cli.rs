#[path = "../../test-support/external_tool.rs"]
mod external_tool;

use lopdf::{
    dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, StringFormat,
};
use serde_json::Value;
use std::{
    env,
    fs::{read, remove_file, write},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::symlink;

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
        "evb-pdf-page-ops-decrypt-{label}-{nonce}-{sequence}.{extension}"
    ))
}

fn run_decrypt(input: &Path, output: &Path, password_file: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"));
    command
        .args(["decrypt", "--input"])
        .arg(input)
        .arg("--output")
        .arg(output);
    if let Some(password_file) = password_file {
        command.arg("--password-file").arg(password_file);
    }
    command.output().unwrap()
}

fn run_append_mutations(input: &Path, output: &Path, mutations: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["save-mutations", "--input"])
        .arg(input)
        .arg("--output")
        .arg(output)
        .arg("--mutations-file")
        .arg(mutations)
        .args(["--modified-at", "D:20260809120000Z", "--append"])
        .output()
        .unwrap()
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

fn write_password_file(path: &Path, password: &str, trailing_newline: bool) {
    let mut file = std::fs::File::create(path).unwrap();
    file.write_all(password.as_bytes()).unwrap();
    if trailing_newline {
        file.write_all(b"\n").unwrap();
    }
}

fn error_envelope(output: &Output) -> Value {
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("invalid native error envelope ({error}): {stderr}"))
}

#[test]
fn decrypt_exits_with_needs_password_when_no_password_is_supplied() {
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
    let password_file = path("correct-password", "txt");
    write(&input, rc4_r3_fixture(USER_PASSWORD)).unwrap();
    // The trailing newline proves the single-newline trim on the password file.
    write_password_file(&password_file, USER_PASSWORD, true);

    let result = run_decrypt(&input, &output, Some(&password_file));

    assert!(
        result.status.success(),
        "decrypt failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let document =
        Document::load_mem(&read(&output).unwrap()).expect("reload decrypted working copy");
    assert!(!document.was_encrypted());
    assert!(!document.is_encrypted());
    let sidecar_path = output.parent().unwrap().join(format!(
        "{}.decrypt.json",
        output.file_name().unwrap().to_string_lossy()
    ));
    let sidecar: Value = serde_json::from_slice(&read(&sidecar_path).unwrap())
        .expect("parse decrypt outcome sidecar");
    assert_eq!(sidecar["outcome"], "rewritten");
    assert_eq!(sidecar["wasEncrypted"], true);
    assert_eq!(sidecar["revision"], 3);

    for file in [input, output, password_file, sidecar_path] {
        let _ = remove_file(file);
    }
}

#[test]
fn decrypt_reports_needs_password_for_a_wrong_password_without_touching_the_output() {
    let input = path("wrong-input", "pdf");
    let output = path("wrong-output", "pdf");
    let password_file = path("wrong-password", "txt");
    write(&input, rc4_r3_fixture(USER_PASSWORD)).unwrap();
    write(&output, b"sentinel-working-copy").unwrap();
    write_password_file(&password_file, "not-the-password", false);

    let result = run_decrypt(&input, &output, Some(&password_file));

    let envelope = error_envelope(&result);
    assert_eq!(envelope["code"], "needs-password");
    assert_eq!(read(&output).unwrap(), b"sentinel-working-copy");

    for file in [input, output, password_file] {
        let _ = remove_file(file);
    }
}

#[test]
fn decrypt_rejects_a_password_file_that_aliases_the_input_or_output() {
    let input = path("alias-input", "pdf");
    let output = path("alias-output", "pdf");
    write(&input, rc4_r3_fixture(USER_PASSWORD)).unwrap();
    write(&output, b"existing-output").unwrap();

    let input_alias = run_decrypt(&input, &output, Some(&input));
    let input_error = error_envelope(&input_alias);
    assert_eq!(input_error["code"], "native-failure");
    assert_eq!(read(&output).unwrap(), b"existing-output");

    let output_alias = run_decrypt(&input, &output, Some(&output));
    let output_error = error_envelope(&output_alias);
    assert_eq!(output_error["code"], "native-failure");
    assert_eq!(read(&output).unwrap(), b"existing-output");

    for file in [input, output] {
        let _ = remove_file(file);
    }
}

#[cfg(unix)]
#[test]
fn decrypt_rejects_a_symlinked_password_file_that_aliases_the_output() {
    let input = path("symlink-input", "pdf");
    let output = path("symlink-output", "pdf");
    let password_link = path("symlink-password", "txt");
    write(&input, rc4_r3_fixture(USER_PASSWORD)).unwrap();
    write(&output, b"existing-output").unwrap();
    symlink(&output, &password_link).unwrap();

    let result = run_decrypt(&input, &output, Some(&password_link));

    let envelope = error_envelope(&result);
    assert_eq!(envelope["code"], "native-failure");
    assert_eq!(read(&output).unwrap(), b"existing-output");

    for file in [input, output, password_link] {
        let _ = remove_file(file);
    }
}

#[test]
fn decrypt_never_echoes_the_password_in_stdout_or_stderr() {
    let input = path("echo-input", "pdf");
    let output = path("echo-output", "pdf");
    let password_file = path("echo-password", "txt");
    let sidecar_path = output.parent().unwrap().join(format!(
        "{}.decrypt.json",
        output.file_name().unwrap().to_string_lossy()
    ));
    write(&input, rc4_r3_fixture(USER_PASSWORD)).unwrap();
    write_password_file(&password_file, USER_PASSWORD, false);

    let failing = run_decrypt(&input, &output, None);
    let succeeding = run_decrypt(&input, &output, Some(&password_file));

    for result in [failing, succeeding] {
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!stdout.contains(USER_PASSWORD));
        assert!(!stderr.contains(USER_PASSWORD));
    }
    let sidecar_bytes = read(&sidecar_path).expect("read decrypt outcome sidecar");
    assert!(!String::from_utf8_lossy(&sidecar_bytes).contains(USER_PASSWORD));

    for file in [input, output, password_file, sidecar_path] {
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
        result.status.success(),
        "decrypt failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !output.exists(),
        "an unprotected file must not be reserialized"
    );
    let sidecar_path = output.parent().unwrap().join(format!(
        "{}.decrypt.json",
        output.file_name().unwrap().to_string_lossy()
    ));
    let sidecar: Value = serde_json::from_slice(&read(&sidecar_path).unwrap())
        .expect("parse decrypt outcome sidecar");
    assert_eq!(sidecar["outcome"], "opened");
    assert_eq!(sidecar["wasEncrypted"], false);

    let _ = remove_file(&input);
    let _ = remove_file(sidecar_path);
}

#[test]
fn decrypt_opens_an_xref_stream_whose_length_an_earlier_section_defines() {
    let input = path("indirect-length-input", "pdf");
    let output = path("indirect-length-output", "pdf");
    write(&input, indirect_xref_length_fixture()).unwrap();

    let result = run_decrypt(&input, &output, None);

    assert!(
        result.status.success(),
        "decrypt failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !output.exists(),
        "an unprotected file must not be reserialized"
    );
    let sidecar_path = output.parent().unwrap().join(format!(
        "{}.decrypt.json",
        output.file_name().unwrap().to_string_lossy()
    ));
    let sidecar: Value = serde_json::from_slice(&read(&sidecar_path).unwrap())
        .expect("parse decrypt outcome sidecar");
    assert_eq!(sidecar["outcome"], "opened");

    let _ = remove_file(&input);
    let _ = remove_file(sidecar_path);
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
        let result = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
            .args(["ocr-text-visibility", "--input"])
            .arg(&input)
            .arg("--pages-file")
            .arg(&pages)
            .output()
            .unwrap();
        let expected = if password.is_empty() {
            "encrypted"
        } else {
            "needs-password"
        };
        assert_eq!(error_envelope(&result)["code"], expected);
        assert!(result.stdout.is_empty());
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
        assert!(!result.status.success(), "overrun with {tail} admitted");
        assert!(String::from_utf8_lossy(&result.stderr).contains("corrupt-xref"));
        let _ = remove_file(input);
        let _ = remove_file(&output);
        let _ = remove_file(format!("{}.decrypt.json", output.display()));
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
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(read(&input).unwrap(), bytes);
    assert!(!output.exists());
    let _ = remove_file(input);
    let _ = remove_file(&output);
    let _ = remove_file(format!("{}.decrypt.json", output.display()));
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
    let password_file = path("aes-strf-identity-pw", "txt");
    let sidecar_path = evb_output.parent().unwrap().join(format!(
        "{}.decrypt.json",
        evb_output.file_name().unwrap().to_string_lossy()
    ));
    write_password_file(&password_file, "reader", false);

    let result = run_decrypt(&input, &evb_output, Some(&password_file));
    assert!(
        result.status.success(),
        "decrypt failed: {}",
        String::from_utf8_lossy(&result.stderr)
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

    for file in [evb_output, qpdf_output, password_file, sidecar_path] {
        let _ = remove_file(file);
    }
}

#[test]
fn decrypt_refuses_aes_eff_identity_with_unsupported_filter_and_no_output() {
    let input = page_engine_fixture("aes-eff-identity.pdf");
    let output = path("aes-eff-identity-out", "pdf");
    let password_file = path("aes-eff-identity-pw", "txt");
    let sidecar_path = output.parent().unwrap().join(format!(
        "{}.decrypt.json",
        output.file_name().unwrap().to_string_lossy()
    ));
    write_password_file(&password_file, "reader", false);

    let result = run_decrypt(&input, &output, Some(&password_file));
    let envelope = error_envelope(&result);
    assert_eq!(envelope["code"], "unsupported-filter");
    assert!(!output.exists());
    assert!(!sidecar_path.exists());

    let _ = remove_file(password_file);
}

#[test]
fn decrypt_accepts_aes_crypt_named_and_refuses_crypt_chain_and_default() {
    let named_input = page_engine_fixture("aes-crypt-named.pdf");
    let evb_output = path("aes-crypt-named-evb", "pdf");
    let qpdf_output = path("aes-crypt-named-qpdf", "pdf");
    let password_file = path("aes-crypt-pw", "txt");
    let sidecar_path = evb_output.parent().unwrap().join(format!(
        "{}.decrypt.json",
        evb_output.file_name().unwrap().to_string_lossy()
    ));
    write_password_file(&password_file, "reader", false);

    let result = run_decrypt(&named_input, &evb_output, Some(&password_file));
    assert!(
        result.status.success(),
        "aes-crypt-named failed: {}",
        String::from_utf8_lossy(&result.stderr)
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
        let sidecar = output.parent().unwrap().join(format!(
            "{}.decrypt.json",
            output.file_name().unwrap().to_string_lossy()
        ));
        let result = run_decrypt(&input, &output, Some(&password_file));
        let envelope = error_envelope(&result);
        assert_eq!(
            envelope["code"], "unsupported-filter",
            "{refused_fixture}: {envelope}"
        );
        assert!(!output.exists(), "{refused_fixture} wrote output");
        assert!(!sidecar.exists(), "{refused_fixture} wrote sidecar");
    }

    for file in [evb_output, qpdf_output, password_file, sidecar_path] {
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
        let password_file = path(&format!("l79-{label}-pw"), "txt");
        let sidecar = output.parent().unwrap().join(format!(
            "{}.decrypt.json",
            output.file_name().unwrap().to_string_lossy()
        ));
        write(&input, encrypted).unwrap();
        write_password_file(&password_file, USER_PASSWORD, false);

        let result = run_decrypt(&input, &output, Some(&password_file));
        assert!(
            result.status.success(),
            "{label} decrypt failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_qpdf_check_exit_zero(&output, label);

        for file in [input, output, password_file, sidecar] {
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
        let admission = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
            .args(["append-admission", "--input"])
            .arg(&input)
            .output()
            .unwrap();
        assert!(
            admission.status.success(),
            "{fixture_name} append-admission failed: {}",
            String::from_utf8_lossy(&admission.stderr)
        );
        let verdict: Value = serde_json::from_slice(&admission.stdout).unwrap();
        assert_eq!(verdict["verdict"], "appendable", "{fixture_name}");

        let geometry = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
            .args(["page-geometry", "--page", "1", "--input"])
            .arg(&input)
            .output()
            .unwrap();
        assert!(
            geometry.status.success(),
            "{fixture_name} page-geometry failed: {}",
            String::from_utf8_lossy(&geometry.stderr)
        );

        let split_out = path(&format!("{fixture_name}-split"), "pdf");
        let split = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
            .args(["split-pages", "--input"])
            .arg(&input)
            .arg("--output")
            .arg(&split_out)
            .arg("--instructions-file")
            .arg(&instructions)
            .output()
            .unwrap();
        assert!(
            split.status.success(),
            "{fixture_name} split-pages failed: {}",
            String::from_utf8_lossy(&split.stderr)
        );
        assert_qpdf_check_exit_zero(&split_out, &format!("{fixture_name} split"));

        let print_out = path(&format!("{fixture_name}-print"), "pdf");
        let print = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
            .args([
                "print-layout",
                "--view-mode",
                "facing",
                "--orientation",
                "portrait",
                "--input",
            ])
            .arg(&input)
            .arg("--output")
            .arg(&print_out)
            .output()
            .unwrap();
        assert!(
            print.status.success(),
            "{fixture_name} print-layout failed: {}",
            String::from_utf8_lossy(&print.stderr)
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
