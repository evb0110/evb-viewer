// Fixtures and regression proofs for the decrypt operation (#171). All
// fixtures are generated in-process with the pinned lopdf, so the tests stay
// hermetic and cover the revisions the writer claims to support: R3 (RC4),
// R4 (AESV2) and R6 (AESV3).

fn decryption_fixture_document() -> Document {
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
    document
}

fn encrypt_fixture(version: lopdf::EncryptionVersion) -> Vec<u8> {
    let mut document = decryption_fixture_document();
    let encryption_state =
        lopdf::EncryptionState::try_from(version).expect("build encryption state");
    document.encrypt(&encryption_state).expect("encrypt fixture");
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("serialize fixture");
    bytes
}

fn rc4_r3_fixture(user_password: &str) -> Vec<u8> {
    encrypt_fixture(
        lopdf::EncryptionVersion::V2 {
            document: &decryption_fixture_document(),
            owner_password: "owner-secret",
            user_password,
            key_length: 128,
            permissions: lopdf::Permissions::all(),
        },
    )
}

fn aesv2_r4_fixture(user_password: &str) -> Vec<u8> {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, CryptFilter};
    let mut crypt_filters = BTreeMap::new();
    crypt_filters.insert(
        b"StdCF".to_vec(),
        std::sync::Arc::new(Aes128CryptFilter) as std::sync::Arc<dyn CryptFilter>,
    );
    encrypt_fixture(
        lopdf::EncryptionVersion::V4 {
            document: &decryption_fixture_document(),
            encrypt_metadata: true,
            crypt_filters,
            stream_filter: b"StdCF".to_vec(),
            string_filter: b"StdCF".to_vec(),
            owner_password: "owner-secret",
            user_password,
            permissions: lopdf::Permissions::all(),
        },
    )
}

fn aesv3_r6_fixture(user_password: &str) -> Vec<u8> {
    encrypt_fixture(aesv3_r6(user_password))
}

fn aesv3_r6(user_password: &str) -> lopdf::EncryptionVersion<'_> {
    use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
    let mut crypt_filters = BTreeMap::new();
    crypt_filters.insert(
        b"StdCF".to_vec(),
        std::sync::Arc::new(Aes256CryptFilter) as std::sync::Arc<dyn CryptFilter>,
    );
    lopdf::EncryptionVersion::V5 {
        encrypt_metadata: true,
        crypt_filters,
        file_encryption_key: &[7u8; 32],
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: "owner-secret",
        user_password,
        permissions: lopdf::Permissions::all(),
    }
}

fn write_fixture(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).expect("write encrypted fixture");
}

#[test]
fn structural_encryption_probe_ignores_an_encrypt_token_in_pdf_content() {
    let input_path = temp_pdf_path("decrypt-structural-probe");
    let mut document = decryption_fixture_document();
    document.add_object(Object::string_literal("page content says /Encrypt"));
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("serialize plaintext fixture");
    write_fixture(&input_path, &bytes);

    assert!(!path_has_encryption_entry(&input_path).expect("probe plaintext trailer"));

    let _ = std::fs::remove_file(&input_path);
}

fn read_outcome_report(output_path: &Path) -> serde_json::Value {
    let sidecar_path = decrypt_outcome_sidecar_path(output_path);
    let bytes = std::fs::read(&sidecar_path)
        .unwrap_or_else(|error| panic!("decrypt outcome sidecar missing: {error}"));
    serde_json::from_slice(&bytes).expect("parse decrypt outcome sidecar")
}

fn assert_encryption_dropped_and_id_preserved(input_path: &Path, output_path: &Path) {
    let input = Document::load_mem_with_options(
        &std::fs::read(input_path).expect("read encrypted input"),
        lopdf::LoadOptions::with_password("user-secret"),
    )
    .expect("reload encrypted input with its password");
    let output = Document::load_mem(&std::fs::read(output_path).expect("read decrypted output"))
        .expect("reload decrypted output");
    assert!(!output.was_encrypted(), "output must not carry encryption state");
    assert!(!output.is_encrypted(), "output trailer must have no /Encrypt entry");
    let input_id = input.trailer.get(b"ID").expect("input trailer /ID");
    let output_id = output.trailer.get(b"ID").expect("output trailer /ID");
    assert_eq!(input_id, output_id, "/ID must survive the decrypt rewrite byte-identical");
    assert!(output.get_pages().contains_key(&1), "page tree must survive the rewrite");
}

#[test]
fn decrypts_an_rc4_r3_user_password_file_and_drops_the_encrypt_dictionary() {
    let input_path = temp_pdf_path("decrypt-r3-input");
    let output_path = temp_pdf_path("decrypt-r3-output");
    write_fixture(&input_path, &rc4_r3_fixture("user-secret"));

    write_decrypted_pdf_with_password(&input_path, &output_path, Some("user-secret"))
        .expect("decrypt R3");

    let report = read_outcome_report(&output_path);
    assert_eq!(report["outcome"], "rewritten");
    assert_eq!(report["wasEncrypted"], true);
    assert_eq!(report["revision"], 3);
    assert_eq!(report["format"], "evb-pdf-decrypt");
    assert_encryption_dropped_and_id_preserved(&input_path, &output_path);

    let _ = std::fs::remove_file(&input_path);
    let _ = std::fs::remove_file(&output_path);
    let _ = std::fs::remove_file(decrypt_outcome_sidecar_path(&output_path));
}

#[test]
fn decrypts_an_aesv2_r4_user_password_file() {
    let input_path = temp_pdf_path("decrypt-r4-input");
    let output_path = temp_pdf_path("decrypt-r4-output");
    write_fixture(&input_path, &aesv2_r4_fixture("user-secret"));

    write_decrypted_pdf_with_password(&input_path, &output_path, Some("user-secret"))
        .expect("decrypt R4");

    let report = read_outcome_report(&output_path);
    assert_eq!(report["outcome"], "rewritten");
    assert_eq!(report["revision"], 4);
    assert_encryption_dropped_and_id_preserved(&input_path, &output_path);

    let _ = std::fs::remove_file(&input_path);
    let _ = std::fs::remove_file(&output_path);
    let _ = std::fs::remove_file(decrypt_outcome_sidecar_path(&output_path));
}

#[test]
fn removes_the_published_pdf_when_its_outcome_sidecar_cannot_be_written() {
    let input_path = temp_pdf_path("decrypt-sidecar-failure-input");
    let output_path = temp_pdf_path("decrypt-sidecar-failure-output");
    let sidecar_path = decrypt_outcome_sidecar_path(&output_path);
    write_fixture(&input_path, &rc4_r3_fixture("user-secret"));
    std::fs::create_dir(&sidecar_path).expect("reserve the sidecar path as a directory");

    let error = write_decrypted_pdf_with_password(&input_path, &output_path, Some("user-secret"))
        .expect_err("sidecar directory must make the decrypt operation fail");
    assert_eq!(
        error.downcast_ref::<NativeError>().unwrap().code,
        NativeErrorCode::Io
    );
    assert!(
        !output_path.exists(),
        "a failed outcome sidecar must not leave a published plaintext PDF"
    );
    assert!(sidecar_path.is_dir());

    let _ = std::fs::remove_dir(&sidecar_path);
    let _ = std::fs::remove_file(&input_path);
}

#[test]
fn decrypts_an_aes256_r6_file_with_the_user_password() {
    let input_path = temp_pdf_path("decrypt-r6-user-input");
    let output_path = temp_pdf_path("decrypt-r6-user-output");
    write_fixture(&input_path, &aesv3_r6_fixture("user-secret"));

    write_decrypted_pdf_with_password(&input_path, &output_path, Some("user-secret"))
        .expect("decrypt R6");

    let report = read_outcome_report(&output_path);
    assert_eq!(report["outcome"], "rewritten");
    assert_eq!(report["revision"], 6);
    assert_encryption_dropped_and_id_preserved(&input_path, &output_path);

    let _ = std::fs::remove_file(&input_path);
    let _ = std::fs::remove_file(&output_path);
    let _ = std::fs::remove_file(decrypt_outcome_sidecar_path(&output_path));
}

#[test]
fn decrypts_an_aes256_r6_file_with_the_owner_password() {
    let input_path = temp_pdf_path("decrypt-r6-owner-input");
    let output_path = temp_pdf_path("decrypt-r6-owner-output");
    write_fixture(&input_path, &aesv3_r6_fixture("user-secret"));

    // Revisions 5 and 6 accept the owner password as well as the user password.
    write_decrypted_pdf_with_password(&input_path, &output_path, Some("owner-secret"))
        .expect("decrypt R6 with the owner password");

    let report = read_outcome_report(&output_path);
    assert_eq!(report["outcome"], "rewritten");
    assert_eq!(report["wasEncrypted"], true);
    let output = Document::load_mem(&std::fs::read(&output_path).expect("read output"))
        .expect("reload decrypted output");
    assert!(!output.is_encrypted());

    let _ = std::fs::remove_file(&input_path);
    let _ = std::fs::remove_file(&output_path);
    let _ = std::fs::remove_file(decrypt_outcome_sidecar_path(&output_path));
}

#[test]
fn reports_needs_password_when_the_password_is_wrong_or_missing() {
    let input_path = temp_pdf_path("decrypt-wrong-input");
    let output_path = temp_pdf_path("decrypt-wrong-output");
    write_fixture(&input_path, &rc4_r3_fixture("user-secret"));

    for password in [Some("wrong"), None] {
        let error = write_decrypted_pdf_with_password(&input_path, &output_path, password)
            .expect_err("wrong or missing password must fail");
        let native_error = error
            .downcast_ref::<NativeError>()
            .unwrap_or_else(|| panic!("expected a typed native error, got {error}"));
        assert_eq!(native_error.code, NativeErrorCode::NeedsPassword);
        assert!(!output_path.exists(), "working copy must stay unmodified");
        assert!(
            !decrypt_outcome_sidecar_path(&output_path).exists(),
            "no sidecar may be written on failure"
        );
    }

    let _ = std::fs::remove_file(&input_path);
}

#[test]
fn reports_unsupported_filter_for_a_public_key_handler() {
    let input_path = temp_pdf_path("decrypt-pubsec-input");
    let output_path = temp_pdf_path("decrypt-pubsec-output");
    let mut document = decryption_fixture_document();
    let encrypt_dict = dictionary! {
        "Filter" => "Adobe.PubSec",
        "V" => 4,
        "R" => 4,
        "O" => Object::String(vec![0u8; 32], StringFormat::Literal),
        "U" => Object::String(vec![0u8; 32], StringFormat::Literal),
        "P" => -1,
    };
    let encrypt_id = document.add_object(encrypt_dict);
    document.trailer.set("Encrypt", Object::Reference(encrypt_id));
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("serialize fixture");
    write_fixture(&input_path, &bytes);

    let error = write_decrypted_pdf_with_password(&input_path, &output_path, None)
        .expect_err("public-key security handler must fail");
    let native_error = error
        .downcast_ref::<NativeError>()
        .unwrap_or_else(|| panic!("expected a typed native error, got {error}"));
    assert_eq!(native_error.code, NativeErrorCode::UnsupportedFilter);

    let _ = std::fs::remove_file(&input_path);
}

#[test]
fn opens_an_owner_restricted_file_silently_by_decrypting_the_working_copy() {
    // Owner-only restriction: an empty user password. lopdf authenticates the
    // empty password at load, so no password needs to reach the user and the
    // working copy is still rewritten to plaintext (never left encrypted).
    let input_path = temp_pdf_path("decrypt-owner-only-input");
    let output_path = temp_pdf_path("decrypt-owner-only-output");
    write_fixture(&input_path, &aesv3_r6_fixture(""));

    write_decrypted_pdf_with_password(&input_path, &output_path, None)
        .expect("owner-restricted file must open silently");

    let report = read_outcome_report(&output_path);
    assert_eq!(report["outcome"], "rewritten");
    assert_eq!(report["wasEncrypted"], true);
    assert_eq!(report["revision"], 6);
    let output = Document::load_mem(&std::fs::read(&output_path).expect("read output"))
        .expect("reload decrypted output");
    assert!(!output.is_encrypted());

    let _ = std::fs::remove_file(&input_path);
    let _ = std::fs::remove_file(&output_path);
    let _ = std::fs::remove_file(decrypt_outcome_sidecar_path(&output_path));
}

// #3614. Keep every encrypted object at its original offset. PDF null bytes
// are whitespace, so a sparse gap before a classic xref needs only a new
// startxref pointer. No large image allocation or checked-in file is needed.
#[cfg(unix)]
fn sparse_encrypted_page(path: &Path, password: &str, gap: u64) {
    use std::io::{Seek, SeekFrom, Write};
    let mut document = decryption_fixture_document();
    document.version = "2.0".into();
    document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    let page = document.get_pages()[&1];
    let content = document.add_object(Stream::new(dictionary! {}, b"0 0 50 50 re f".to_vec()));
    let page = document.get_dictionary_mut(page).unwrap();
    page.set("Resources", dictionary! {});
    page.set("Contents", content);
    let state = lopdf::EncryptionState::try_from(aesv3_r6(password)).unwrap();
    document.encrypt(&state).unwrap();
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    let xref = bytes.windows(6).rposition(|s| s == b"\nxref\n").unwrap() + 1;
    let pointer = bytes.windows(9).rposition(|s| s == b"startxref").unwrap();
    let mut file = std::fs::File::create(path).unwrap();
    file.write_all(&bytes[..xref]).unwrap();
    let offset = file.seek(SeekFrom::Start(xref as u64 + gap)).unwrap();
    file.write_all(&bytes[xref..pointer]).unwrap();
    writeln!(file, "startxref\n{offset}\n%%EOF").unwrap();
    drop(file);
    assert!(path_has_encryption_entry(path).unwrap());
}

#[cfg(unix)]
fn check_empty_password_page(gap: u64) {
    let files = RemovePdfFilesOnDrop([temp_pdf_path("owner-only"), temp_pdf_path("plain")]);
    let [input, output] = &files.0;
    sparse_encrypted_page(input, "", gap);
    let report =
        crate::test_requests::execute(Op::DecryptFile, &[input], Some(output), 0, &[], &[])
            .expect("empty user password must yield a decrypted working copy");
    let report: serde_json::Value = serde_json::from_slice(&report).unwrap();
    assert_eq!(report["outcome"], "rewritten");
    assert_eq!(report["wasEncrypted"], true);
    let plain = Document::load(output).unwrap();
    assert!(!plain.was_encrypted() && !plain.is_encrypted());
    let pages = plain.get_pages();
    assert_eq!(pages.len(), 1);
    assert_eq!(
        plain.get_page_content(pages[&1]).as_slice(),
        b"0 0 50 50 re f\n"
    );
}

#[cfg(unix)]
#[test]
fn empty_password_page_opens_through_the_file_request() {
    check_empty_password_page(1024 * 1024);
}

#[cfg(unix)]
#[test]
#[ignore = "#3614: the pinned reader refuses encrypted sources above 512 MiB before authentication"]
fn empty_password_page_opens_above_512_mib() {
    check_empty_password_page(512 * 1024 * 1024);
}

#[cfg(unix)]
#[test]
fn a_large_password_required_file_never_publishes_an_unauthenticated_copy() {
    let files = RemovePdfFilesOnDrop([temp_pdf_path("locked-large"), temp_pdf_path("plain")]);
    let [input, output] = &files.0;
    sparse_encrypted_page(input, "required", 512 * 1024 * 1024);
    let error = crate::test_requests::execute(Op::DecryptFile, &[input], Some(output), 0, &[], &[])
        .expect_err("opening without the required password");
    assert!(
        matches!(
            error.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::TooLarge | NativeErrorCode::NeedsPassword
        ),
        "{error}"
    );
    assert!(!output.exists());
}

#[test]
fn opens_an_unencrypted_file_silently_without_rewriting() {
    let input_path = temp_pdf_path("decrypt-plain-input");
    let output_path = temp_pdf_path("decrypt-plain-output");
    let mut document = decryption_fixture_document();
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("serialize fixture");
    write_fixture(&input_path, &bytes);

    write_decrypted_pdf_with_password(&input_path, &output_path, Some("ignored"))
        .expect("unencrypted input must open without a rewrite");

    let report = read_outcome_report(&output_path);
    assert_eq!(report["outcome"], "opened");
    assert_eq!(report["wasEncrypted"], false);
    assert_eq!(report["revision"], serde_json::Value::Null);
    assert!(!output_path.exists(), "unprotected files are never reserialized");

    let _ = std::fs::remove_file(&input_path);
    let _ = std::fs::remove_file(decrypt_outcome_sidecar_path(&output_path));
}

#[test]
fn refuses_to_decrypt_when_the_output_aliases_the_input() {
    let input_path = temp_pdf_path("decrypt-alias-input");
    let input = rc4_r3_fixture("user-secret");
    write_fixture(&input_path, &input);

    let error = write_decrypted_pdf_with_password(&input_path, &input_path, Some("user-secret"))
        .expect_err("decrypt must reject an aliased output path");
    assert!(error.to_string().contains("Output aliases an input file"));
    assert_eq!(std::fs::read(&input_path).unwrap(), input);

    let _ = std::fs::remove_file(&input_path);
}

#[test]
fn refuses_an_incremental_append_onto_an_empty_password_encrypted_base() {
    // #154 hazard: lopdf auto-decrypts empty-password files, so is_encrypted()
    // is false after load. The widened guard must still refuse the append.
    let input_path = temp_pdf_path("decrypt-append-input");
    let output_path = temp_pdf_path("decrypt-append-output");
    write_fixture(&input_path, &aesv2_r4_fixture(""));

    let error = append_native_mutations_path(
        &input_path,
        &output_path,
        &NativeMutationsFile::default(),
        "D:20260809120000Z",
        None,
    )
    .expect_err("an encrypted base must refuse incremental appends");
    let native_error = error
        .downcast_ref::<NativeError>()
        .unwrap_or_else(|| panic!("expected a typed native error, got {error}"));
    assert_eq!(native_error.code, NativeErrorCode::Encrypted);

    let _ = std::fs::remove_file(&input_path);
}

#[test]
fn encryption_probe_counts_the_xref_bytes_a_chain_consumes_not_its_read_windows() {
    // Each revision's xref table is a few dozen bytes, but the probe reads a
    // 64 MiB window from every offset. Those windows overlap the later
    // revisions, so summing them rejects a chain whose tables do not overlap.
    const REVISIONS: u64 = 20;
    const SPACING: u64 = 32 * 1024 * 1024;
    let path = temp_pdf_path("xref-probe-revision-windows");
    let mut file = std::fs::File::create(&path).unwrap();
    let mut previous = None;
    for revision in 0..REVISIONS {
        let offset = revision * SPACING;
        let prev = previous.map(|prev| format!("/Prev {prev}")).unwrap_or_default();
        let section = format!(
            "xref\n0 1\n0000000000 65535 f \ntrailer\n<</Size 1{prev}/Root 1 0 R>>\nstartxref\n{offset}\n%%EOF\n"
        );
        file.seek(std::io::SeekFrom::Start(offset)).unwrap();
        file.write_all(section.as_bytes()).unwrap();
        previous = Some(offset);
    }
    drop(file);

    assert!(!path_has_encryption_entry(&path).unwrap());
    remove_file(&path).unwrap();
}

#[test]
fn encryption_probe_rejects_a_section_embedded_in_another_sections_span() {
    // The root trailer's literal string holds a whole xref section, and /Prev
    // reaches it. The root's consumed bytes cover that section, so the two
    // spans overlap. The padding keeps the summed consumed bytes below the
    // file length, so only the span check can refuse the chain.
    let root = b"%PDF-1.7\n".len() + 4096;
    let head = "xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 1 /Padding (";
    let embedded = root + head.len();
    let mut bytes = b"%PDF-1.7\n".to_vec();
    bytes.resize(root - 1, b'%');
    bytes.push(b'\n');
    bytes.extend_from_slice(head.as_bytes());
    bytes.extend_from_slice(b"xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 1 >>\n");
    bytes.extend_from_slice(format!(") /Prev {embedded} >>\nstartxref\n{root}\n%%EOF\n").as_bytes());
    let path = temp_pdf_path("xref-probe-embedded-section");
    std::fs::write(&path, bytes).unwrap();

    let error = path_has_encryption_entry(&path)
        .expect_err("a section inside another section's span must fail closed");
    assert_eq!(
        error.downcast_ref::<NativeError>().unwrap().code,
        NativeErrorCode::CorruptXref
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn encryption_probe_rejects_an_xref_stream_whose_declared_length_overruns_the_file() {
    let root = b"%PDF-1.7\n".len();
    let stream = "1 0 obj\n<< /Type /XRef /Size 1 /W [1 1 1] /Length 999999999 >>\nstream\nx\nendstream\nendobj\n";
    let bytes = format!("%PDF-1.7\n{stream}startxref\n{root}\n%%EOF\n");
    let path = temp_pdf_path("xref-stream-declared-overrun");
    std::fs::write(&path, bytes).unwrap();

    let error = path_has_encryption_entry(&path)
        .expect_err("a declared xref stream length past the file end must fail closed");
    assert_eq!(
        error.downcast_ref::<NativeError>().unwrap().code,
        NativeErrorCode::CorruptXref
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn encryption_probe_does_not_read_an_indirect_xref_stream_length_as_its_size() {
    // `999999999 0 R` names an object the probe does not resolve, so its first
    // number must not become a declared length that overruns the file.
    let root = b"%PDF-1.7\n".len();
    let stream = "1 0 obj\n<< /Type /XRef /Size 1 /W [1 1 1] /Length 999999999 0 R >>\nstream\nx\nendstream\nendobj\n";
    let bytes = format!("%PDF-1.7\n{stream}startxref\n{root}\n%%EOF\n");
    let path = temp_pdf_path("xref-stream-indirect-length");
    std::fs::write(&path, bytes).unwrap();

    assert!(!path_has_encryption_entry(&path).unwrap());
    let _ = std::fs::remove_file(path);
}

#[test]
fn page_geometry_refuses_a_password_protected_file_as_encrypted() {
    let path = temp_pdf_path("page-geometry-password");
    write_fixture(&path, &rc4_r3_fixture("secret"));
    let error = write_page_geometry(&path, 1, &mut Vec::new()).unwrap_err();
    remove_file(&path).unwrap();
    assert_eq!(
        error.downcast_ref::<NativeError>().unwrap().code,
        NativeErrorCode::Encrypted
    );
}

#[test]
fn decrypt_preserves_stream_bytes_under_stmf_identity_and_strings_under_strf_identity() {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, CryptFilter};
    let expected_stream = b"BT /F1 12 Tf (clear-stream) Tj ET".to_vec();
    let mut document = decryption_fixture_document();
    let content_id = document.add_object(Stream::new(dictionary! {}, expected_stream.clone()));
    let page_id = *document.get_pages().get(&1).unwrap();
    document
        .get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Contents", content_id);
    let catalog_id = document.trailer.get(b"Root").unwrap().as_reference().unwrap();
    document
        .get_object_mut(catalog_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Lang", Object::string_literal("en-US"));

    let mut crypt_filters = BTreeMap::new();
    crypt_filters.insert(
        b"StdCF".to_vec(),
        std::sync::Arc::new(Aes128CryptFilter) as std::sync::Arc<dyn CryptFilter>,
    );
    let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V4 {
        document: &document,
        encrypt_metadata: true,
        crypt_filters,
        stream_filter: b"Identity".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: "owner-secret",
        user_password: "user-secret",
        permissions: lopdf::Permissions::all(),
    })
    .unwrap();
    document.encrypt(&state).unwrap();
    let mut encrypted = Vec::new();
    document.save_to(&mut encrypted).unwrap();

    let input_path = temp_pdf_path("decrypt-stmf-identity-input");
    let output_path = temp_pdf_path("decrypt-stmf-identity-output");
    write_fixture(&input_path, &encrypted);

    write_decrypted_pdf_with_password(&input_path, &output_path, Some("user-secret"))
        .expect("/StmF /Identity must decrypt cleanly");

    let decrypted = Document::load_mem(&std::fs::read(&output_path).unwrap()).unwrap();
    let stream = decrypted
        .get_object(content_id)
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(stream.content, expected_stream);
    let lang = decrypted.catalog().unwrap().get(b"Lang").unwrap().as_str().unwrap();
    assert_eq!(lang, b"en-US");

    let _ = std::fs::remove_file(&input_path);
    let _ = std::fs::remove_file(&output_path);
    let _ = std::fs::remove_file(decrypt_outcome_sidecar_path(&output_path));
}

#[test]
fn decrypt_refuses_undefined_stmf_or_strf_filter_without_writing_output() {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, CryptFilter};
    for (label, stream_filter, string_filter) in [
        ("undefined-stmf", b"MissingCF".as_slice(), b"StdCF".as_slice()),
        ("undefined-strf", b"StdCF".as_slice(), b"MissingCF".as_slice()),
    ] {
        let mut document = decryption_fixture_document();
        let mut crypt_filters = BTreeMap::new();
        crypt_filters.insert(
            b"StdCF".to_vec(),
            std::sync::Arc::new(Aes128CryptFilter) as std::sync::Arc<dyn CryptFilter>,
        );
        let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V4 {
            document: &document,
            encrypt_metadata: true,
            crypt_filters,
            stream_filter: stream_filter.to_vec(),
            string_filter: string_filter.to_vec(),
            owner_password: "owner-secret",
            user_password: "user-secret",
            permissions: lopdf::Permissions::all(),
        })
        .unwrap();
        document.encrypt(&state).unwrap();
        let mut encrypted = Vec::new();
        document.save_to(&mut encrypted).unwrap();

        let input_path = temp_pdf_path(&format!("decrypt-{label}-input"));
        let output_path = temp_pdf_path(&format!("decrypt-{label}-output"));
        write_fixture(&input_path, &encrypted);

        let error = write_decrypted_pdf_with_password(&input_path, &output_path, Some("user-secret"))
            .expect_err("undefined /CF filter must be refused");
        assert_eq!(
            error.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::UnsupportedFilter,
            "{label}"
        );
        assert!(!output_path.exists(), "{label} must not write an output file");
        assert!(
            !decrypt_outcome_sidecar_path(&output_path).exists(),
            "{label} must not write a sidecar"
        );

        let _ = std::fs::remove_file(&input_path);
    }
}

#[test]
fn decrypt_refuses_differing_eff_only_when_embedded_files_exist() {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, CryptFilter};
    for has_embedded in [true, false] {
        let mut document = decryption_fixture_document();
        if has_embedded {
            let ef_stream_id = document.add_object(Stream::new(
                dictionary! { "Type" => "EmbeddedFile" },
                b"CLEAR EMBEDDED FILE".to_vec(),
            ));
            let filespec_id = document.add_object(dictionary! {
                "Type" => "Filespec",
                "F" => "sample.txt",
                "EF" => dictionary! { "F" => ef_stream_id },
            });
            let catalog_id = document.trailer.get(b"Root").unwrap().as_reference().unwrap();
            document
                .get_object_mut(catalog_id)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("AF", vec![Object::Reference(filespec_id)]);
        }
        let mut crypt_filters = BTreeMap::new();
        crypt_filters.insert(
            b"StdCF".to_vec(),
            std::sync::Arc::new(Aes128CryptFilter) as std::sync::Arc<dyn CryptFilter>,
        );
        let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V4 {
            document: &document,
            encrypt_metadata: true,
            crypt_filters,
            stream_filter: b"StdCF".to_vec(),
            string_filter: b"StdCF".to_vec(),
            owner_password: "owner-secret",
            user_password: "user-secret",
            permissions: lopdf::Permissions::all(),
        })
        .unwrap();
        document.encrypt(&state).unwrap();
        let encrypt_id = document
            .trailer
            .get(b"Encrypt")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_object_mut(encrypt_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("EFF", Object::Name(b"Identity".to_vec()));
        let mut encrypted = Vec::new();
        document.save_to(&mut encrypted).unwrap();

        let label = if has_embedded { "with-ef" } else { "without-ef" };
        let input_path = temp_pdf_path(&format!("decrypt-eff-{label}-input"));
        let output_path = temp_pdf_path(&format!("decrypt-eff-{label}-output"));
        write_fixture(&input_path, &encrypted);

        let result = write_decrypted_pdf_with_password(&input_path, &output_path, Some("user-secret"));
        if has_embedded {
            let error = result.expect_err("differing /EFF with embedded files must fail");
            assert_eq!(
                error.downcast_ref::<NativeError>().unwrap().code,
                NativeErrorCode::UnsupportedFilter
            );
            assert!(!output_path.exists());
            assert!(!decrypt_outcome_sidecar_path(&output_path).exists());
        } else {
            result.expect("differing /EFF without embedded files is safe to decrypt");
            assert!(output_path.exists());
            let _ = std::fs::remove_file(&output_path);
            let _ = std::fs::remove_file(decrypt_outcome_sidecar_path(&output_path));
        }

        let _ = std::fs::remove_file(&input_path);
    }
}

#[test]
fn decrypt_recomputes_trailer_size_for_classic_and_xref_stream_outputs() {
    for (label, xref_type) in [
        ("classic", lopdf::xref::XrefType::CrossReferenceTable),
        ("xref-stream", lopdf::xref::XrefType::CrossReferenceStream),
    ] {
        let mut document = decryption_fixture_document();
        document.reference_table.cross_reference_type = xref_type;
        let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V2 {
            document: &document,
            owner_password: "owner-secret",
            user_password: "user-secret",
            key_length: 128,
            permissions: lopdf::Permissions::all(),
        })
        .unwrap();
        document.encrypt(&state).unwrap();
        let mut encrypted = Vec::new();
        document.save_to(&mut encrypted).unwrap();

        let input_path = temp_pdf_path(&format!("decrypt-size-{label}-input"));
        let output_path = temp_pdf_path(&format!("decrypt-size-{label}-output"));
        write_fixture(&input_path, &encrypted);

        write_decrypted_pdf_with_password(&input_path, &output_path, Some("user-secret")).unwrap();

        let decrypted = Document::load_mem(&std::fs::read(&output_path).unwrap()).unwrap();
        let size = decrypted.trailer.get(b"Size").unwrap().as_i64().unwrap() as u32;
        let highest_id = decrypted.objects.keys().map(|&(id, _)| id).max().unwrap();
        assert_eq!(size, highest_id + 1, "{label} trailer /Size must be exact");

        let _ = std::fs::remove_file(&input_path);
        let _ = std::fs::remove_file(&output_path);
        let _ = std::fs::remove_file(decrypt_outcome_sidecar_path(&output_path));
    }
}
