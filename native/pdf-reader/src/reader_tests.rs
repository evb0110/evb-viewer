//! Integration and unit tests for `evb-pdf-reader`:
//! - Sparse plaintext range reading
//! - Standard ISO 32000-1/2 bounded decryption (owner-locked, user-password,
//!   L-02 unsupported crypt filters, oversized encrypted PDFs)
//! - Read-only `outline` and `metadata` viewer queries
//! - Read-only `/AP /N` appearance flattening (`viewer_flatten_readonly`)
//! - `ReaderRequestRunner` `EPPO` v6 framing (op 54, op 55, `close`, invalid ops)

use crate::load_policy::MAX_ENCODED_PDF_BYTES;
use crate::pdf_source::{ByteSource, ViewerSourceSession};
use crate::reader_runner::{
    ReaderHostIo, ReaderRequestRunner, BYTES_HEADER_BYTES, OP_READ_VIEWER_DATA,
    OP_READ_VIEWER_SLICE, REQUEST_MAGIC, REQUEST_VERSION_FILES, RESPONSE_JSON,
    RESPONSE_VIEWER_SLICE,
};
use evb_pdf_wasm_support::{NativeError, NativeErrorCode};
use lopdf::encryption::crypt_filters::{Aes128CryptFilter, CryptFilter};
use lopdf::{
    dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream,
    StringFormat,
};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone)]
struct RecordingHost {
    bytes: Rc<Vec<u8>>,
    bytes_read: Rc<Cell<u64>>,
    reads: Rc<RefCell<Vec<(u64, usize)>>>,
}

impl RecordingHost {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes: Rc::new(bytes),
            bytes_read: Rc::new(Cell::new(0)),
            reads: Rc::new(RefCell::new(Vec::new())),
        }
    }

    fn total_bytes_read(&self) -> u64 {
        self.bytes_read.get()
    }
}

impl ByteSource for RecordingHost {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.bytes_read
            .set(self.bytes_read.get().saturating_add(buffer.len() as u64));
        self.reads.borrow_mut().push((offset, buffer.len()));
        self.bytes.as_slice().read_at(offset, buffer)
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
        self.bytes_read
            .set(self.bytes_read.get().saturating_add(len));
        self.bytes.as_slice().copy_range(offset, len, output)
    }
}

impl ReaderHostIo for RecordingHost {
    fn source_len(&self, source: u32) -> io::Result<u64> {
        if source != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid source index",
            ));
        }
        Ok(self.bytes.len() as u64)
    }

    fn source_read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if source != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid source index",
            ));
        }
        self.read_at(offset, buffer)
    }
}

fn build_eppo_v6_request(
    operation: u32,
    source_count: u32,
    session_id: u32,
    pages: &[u32],
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + pages.len() * 4 + payload.len());
    out.extend_from_slice(REQUEST_MAGIC);
    out.extend_from_slice(&REQUEST_VERSION_FILES.to_le_bytes());
    out.extend_from_slice(&operation.to_le_bytes());
    out.extend_from_slice(&source_count.to_le_bytes());
    out.extend_from_slice(&session_id.to_le_bytes());
    out.extend_from_slice(&(pages.len() as u32).to_le_bytes());
    for &page in pages {
        out.extend_from_slice(&page.to_le_bytes());
    }
    out.extend_from_slice(payload);
    out
}

fn decode_framed_response(bytes: &[u8]) -> (u32, &[u8]) {
    assert!(bytes.len() >= BYTES_HEADER_BYTES);
    let kind = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    assert_eq!(bytes.len(), BYTES_HEADER_BYTES + len);
    (kind, &bytes[BYTES_HEADER_BYTES..])
}

fn native_error_code(error: &(dyn std::error::Error + 'static)) -> Option<NativeErrorCode> {
    error.downcast_ref::<NativeError>().map(|e| e.code)
}

fn utf16be_bom_string(text: &str) -> Object {
    let mut bytes = vec![0xFE, 0xFF];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    Object::String(bytes, StringFormat::Hexadecimal)
}

fn build_rich_test_document(spacer_bytes_per_extra_page: usize) -> Document {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });

    let content_1 = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 14 Tf 72 720 Td (Hello Reader Page One) Tj ET".to_vec(),
    ));
    let page_1 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => resources_id,
        "Contents" => content_1,
    });

    let mut page_2_content = b"BT /F1 14 Tf 72 720 Td (Second Page Body) Tj ET".to_vec();
    if spacer_bytes_per_extra_page > 0 {
        let spacer_id = doc.add_object(Stream::new(
            dictionary! {},
            vec![b'A'; spacer_bytes_per_extra_page],
        ));
        let _ = spacer_id;
        page_2_content.extend_from_slice(&[b' '; 64]);
    }
    let content_2 = doc.add_object(Stream::new(dictionary! {}, page_2_content));
    let page_2 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => resources_id,
        "Contents" => content_2,
    });

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_1.into(), page_2.into()],
            "Count" => 2,
        }),
    );

    // Outlines: Chapter 1 -> Page 1 (with child Section 1.1 -> named dest "sec11"), Chapter 2 -> Page 2.
    let outlines_id = doc.new_object_id();
    let ch1_id = doc.new_object_id();
    let sec11_id = doc.new_object_id();
    let ch2_id = doc.new_object_id();

    doc.objects.insert(
        sec11_id,
        Object::Dictionary(dictionary! {
            "Title" => Object::string_literal("Section 1.1"),
            "Parent" => ch1_id,
            "Dest" => Object::string_literal("sec11"),
        }),
    );
    doc.objects.insert(
        ch1_id,
        Object::Dictionary(dictionary! {
            "Title" => Object::string_literal("Chapter 1"),
            "Parent" => outlines_id,
            "Next" => ch2_id,
            "First" => sec11_id,
            "Last" => sec11_id,
            "Count" => 1,
            "Dest" => vec![page_1.into(), Object::Name(b"Fit".to_vec())],
        }),
    );
    doc.objects.insert(
        ch2_id,
        Object::Dictionary(dictionary! {
            "Title" => utf16be_bom_string("Глава 2"),
            "Parent" => outlines_id,
            "Prev" => ch1_id,
            "Dest" => vec![page_2.into(), Object::Name(b"Fit".to_vec())],
        }),
    );
    doc.objects.insert(
        outlines_id,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => ch1_id,
            "Last" => ch2_id,
            "Count" => 3,
        }),
    );

    let dests_id = doc.add_object(dictionary! {
        "Names" => vec![
            Object::string_literal("sec11"),
            Object::Array(vec![page_2.into(), Object::Name(b"Fit".to_vec())]),
        ],
    });
    let names_id = doc.add_object(dictionary! {
        "Dests" => dests_id,
    });

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines_id,
        "Names" => names_id,
    });
    let info_id = doc.add_object(dictionary! {
        "Title" => utf16be_bom_string("EVB Reader Spec — Тест"),
        "Author" => Object::string_literal("EVB Authors"),
        "Subject" => Object::string_literal("PDF Reader Core"),
        "Keywords" => Object::string_literal("pdf, reader, wasm"),
        "Creator" => Object::string_literal("EVB Test Suite"),
        "Producer" => Object::string_literal("lopdf"),
        "CreationDate" => Object::string_literal("D:20260401120000Z"),
        "ModDate" => Object::string_literal("D:20260402130000Z"),
    });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set("Info", info_id);
    doc.trailer.set(
        "ID",
        Object::Array(vec![
            Object::String((1u8..=16).collect(), StringFormat::Literal),
            Object::String((1u8..=16).rev().collect(), StringFormat::Literal),
        ]),
    );
    doc
}

fn save_doc(doc: &mut Document) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn encrypt_v4_aes128(mut doc: Document, owner_password: &str, user_password: &str) -> Vec<u8> {
    let mut crypt_filters = BTreeMap::new();
    crypt_filters.insert(
        b"StdCF".to_vec(),
        Arc::new(Aes128CryptFilter) as Arc<dyn CryptFilter>,
    );
    let state = EncryptionState::try_from(EncryptionVersion::V4 {
        document: &doc,
        encrypt_metadata: true,
        crypt_filters,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password,
        user_password,
        permissions: Permissions::all(),
    })
    .unwrap();
    doc.encrypt(&state).unwrap();
    save_doc(&mut doc)
}

#[test]
fn plaintext_range_reading_is_sparse_and_avoids_reading_unrelated_streams() {
    let mut doc = build_rich_test_document(512 * 1024);
    let pdf_bytes = save_doc(&mut doc);
    assert!(pdf_bytes.len() > 512 * 1024);

    let host = RecordingHost::new(pdf_bytes.clone());
    let mut session =
        ViewerSourceSession::persistent_decrypting(host.clone(), pdf_bytes.len() as u64).unwrap();

    let doc_json: Value =
        serde_json::from_slice(&session.read_viewer_data(br#"{"kind":"document"}"#).unwrap())
            .unwrap();
    assert_eq!(doc_json["kind"], "document");
    assert_eq!(doc_json["pageCount"], 2);
    assert_eq!(doc_json["hasDestinations"], true);

    let meta_json: Value =
        serde_json::from_slice(&session.read_viewer_data(br#"{"kind":"metadata"}"#).unwrap())
            .unwrap();
    assert_eq!(meta_json["kind"], "metadata");
    assert_eq!(meta_json["isEncrypted"], false);
    assert_eq!(meta_json["title"], "EVB Reader Spec — Тест");

    let slice = session
        .read_viewer_slice_with_prefix(1, br#"{"intent":"display","box":"view"}"#, 0)
        .unwrap();
    let parsed_slice = Document::load_mem(&slice).unwrap();
    assert_eq!(parsed_slice.get_pages().len(), 1);

    // Sparse range reader must never read the 512 KiB unrelated spacer stream.
    assert!(
        host.total_bytes_read() < (pdf_bytes.len() as u64) / 3,
        "expected sparse read << file size, read {} of {} bytes",
        host.total_bytes_read(),
        pdf_bytes.len()
    );
}

#[test]
fn owner_locked_pdf_decrypts_automatically_for_document_text_metadata_outline_and_slice() {
    let pdf_bytes = encrypt_v4_aes128(build_rich_test_document(0), "owner-secret", "");

    // First verify default `RefuseEncrypted` policy still returns `Encrypted` (preserving pdf-page-ops).
    let mut strict_session =
        ViewerSourceSession::request(pdf_bytes.as_slice(), pdf_bytes.len() as u64).unwrap();
    let strict_err = strict_session
        .read_viewer_data(br#"{"kind":"document"}"#)
        .unwrap_err();
    assert_eq!(
        native_error_code(strict_err.as_ref()),
        Some(NativeErrorCode::Encrypted)
    );

    // Now verify `DecryptBounded` automatically unlocks owner-locked PDFs when password is omitted.
    let mut session =
        ViewerSourceSession::persistent_decrypting(pdf_bytes.as_slice(), pdf_bytes.len() as u64)
            .unwrap();

    let doc_json: Value =
        serde_json::from_slice(&session.read_viewer_data(br#"{"kind":"document"}"#).unwrap())
            .unwrap();
    assert_eq!(doc_json["pageCount"], 2);

    let meta_json: Value =
        serde_json::from_slice(&session.read_viewer_data(br#"{"kind":"metadata"}"#).unwrap())
            .unwrap();
    assert_eq!(meta_json["isEncrypted"], true);
    assert_eq!(meta_json["title"], "EVB Reader Spec — Тест");
    assert_eq!(meta_json["author"], "EVB Authors");

    let text_json: Value = serde_json::from_slice(
        &session
            .read_viewer_data(
                br#"{"kind":"text","pageNumber":1,"options":{"includeMarkedContent":false,"disableNormalization":false}}"#,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(text_json["kind"], "text");
    let joined_text: String = text_json["content"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["str"].as_str())
        .collect();
    assert!(
        joined_text.contains("Hello Reader Page One"),
        "expected decrypted page text, got: {joined_text:?}"
    );

    let outline_json: Value =
        serde_json::from_slice(&session.read_viewer_data(br#"{"kind":"outline"}"#).unwrap())
            .unwrap();
    assert_eq!(outline_json["kind"], "outline");
    assert_eq!(outline_json["items"].as_array().unwrap().len(), 2);

    let slice = session
        .read_viewer_slice_with_prefix(1, br#"{"intent":"display","box":"view"}"#, 0)
        .unwrap();
    let parsed_slice = Document::load_mem(&slice).unwrap();
    assert!(!parsed_slice.is_encrypted());
    assert_eq!(parsed_slice.get_pages().len(), 1);
}

#[test]
fn user_password_pdf_rejects_wrong_password_and_unlocks_with_correct_password() {
    let pdf_bytes = encrypt_v4_aes128(build_rich_test_document(0), "owner-secret", "user-pass-42");

    let mut session =
        ViewerSourceSession::persistent_decrypting(pdf_bytes.as_slice(), pdf_bytes.len() as u64)
            .unwrap();

    // Missing password -> NeedsPassword.
    let err_missing = session
        .read_viewer_data(br#"{"kind":"document"}"#)
        .unwrap_err();
    assert_eq!(
        native_error_code(err_missing.as_ref()),
        Some(NativeErrorCode::NeedsPassword)
    );

    // Wrong password -> NeedsPassword.
    let err_wrong = session
        .read_viewer_data(br#"{"kind":"document","password":"wrong"}"#)
        .unwrap_err();
    assert_eq!(
        native_error_code(err_wrong.as_ref()),
        Some(NativeErrorCode::NeedsPassword)
    );

    // Right password -> unlocks and caches decrypted session!
    let doc_json: Value = serde_json::from_slice(
        &session
            .read_viewer_data(br#"{"kind":"document","password":"user-pass-42"}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(doc_json["pageCount"], 2);

    // Subsequent queries on the same session reuse the decrypted buffer without resending password.
    let meta_json: Value =
        serde_json::from_slice(&session.read_viewer_data(br#"{"kind":"metadata"}"#).unwrap())
            .unwrap();
    assert_eq!(meta_json["isEncrypted"], true);
    assert_eq!(meta_json["author"], "EVB Authors");

    let text_json: Value = serde_json::from_slice(
        &session
            .read_viewer_data(
                br#"{"kind":"text","pageNumber":1,"options":{"includeMarkedContent":false,"disableNormalization":false}}"#,
            )
            .unwrap(),
    )
    .unwrap();
    let joined_text: String = text_json["content"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["str"].as_str())
        .collect();
    assert!(joined_text.contains("Hello Reader Page One"));

    // Stateless slice with password directly in slice options also works.
    let mut slice_session =
        ViewerSourceSession::request_decrypting(pdf_bytes.as_slice(), pdf_bytes.len() as u64)
            .unwrap();
    let slice_err = slice_session
        .read_viewer_slice_with_prefix(1, br#"{"intent":"display","password":"nope"}"#, 0)
        .unwrap_err();
    assert_eq!(
        native_error_code(slice_err.as_ref()),
        Some(NativeErrorCode::NeedsPassword)
    );
    let slice = slice_session
        .read_viewer_slice_with_prefix(1, br#"{"intent":"display","password":"user-pass-42"}"#, 0)
        .unwrap();
    let parsed_slice = Document::load_mem(&slice).unwrap();
    assert_eq!(parsed_slice.get_pages().len(), 1);
}

#[test]
fn l02_preflight_refuses_undefined_stmf_and_separate_eff_with_embedded_files() {
    // Case A: /StmF names a filter not declared in /CF -> UnsupportedFilter.
    let mut doc_undefined_stmf = build_rich_test_document(0);
    let mut cf_a = BTreeMap::new();
    cf_a.insert(
        b"StdCF".to_vec(),
        Arc::new(Aes128CryptFilter) as Arc<dyn CryptFilter>,
    );
    let state_a = EncryptionState::try_from(EncryptionVersion::V4 {
        document: &doc_undefined_stmf,
        encrypt_metadata: true,
        crypt_filters: cf_a,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: "owner",
        user_password: "",
        permissions: Permissions::all(),
    })
    .unwrap();
    doc_undefined_stmf.encrypt(&state_a).unwrap();
    let enc_id_a = doc_undefined_stmf
        .trailer
        .get(b"Encrypt")
        .unwrap()
        .as_reference()
        .unwrap();
    doc_undefined_stmf
        .get_object_mut(enc_id_a)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("StmF", Object::Name(b"Bogus".to_vec()));
    let bytes_undefined_stmf = save_doc(&mut doc_undefined_stmf);

    let mut session = ViewerSourceSession::request_decrypting(
        bytes_undefined_stmf.as_slice(),
        bytes_undefined_stmf.len() as u64,
    )
    .unwrap();
    let err = session
        .read_viewer_data(br#"{"kind":"document"}"#)
        .unwrap_err();
    assert_eq!(
        native_error_code(err.as_ref()),
        Some(NativeErrorCode::UnsupportedFilter),
        "expected UnsupportedFilter for undefined /StmF, got: {err}"
    );

    // Case B: Separate /EFF != /StmF with an /EmbeddedFile stream -> UnsupportedFilter.
    let mut doc = build_rich_test_document(0);
    let ef_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "EmbeddedFile" },
        b"embedded payload".to_vec(),
    ));
    let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    doc.get_object_mut(catalog_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("XEmbedded", ef_id);
    let mut crypt_filters = BTreeMap::new();
    crypt_filters.insert(
        b"StdCF".to_vec(),
        Arc::new(Aes128CryptFilter) as Arc<dyn CryptFilter>,
    );
    let state = EncryptionState::try_from(EncryptionVersion::V4 {
        document: &doc,
        encrypt_metadata: true,
        crypt_filters,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: "owner",
        user_password: "",
        permissions: Permissions::all(),
    })
    .unwrap();
    doc.encrypt(&state).unwrap();
    let enc_id = doc.trailer.get(b"Encrypt").unwrap().as_reference().unwrap();
    doc.get_object_mut(enc_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("EFF", Object::Name(b"Identity".to_vec()));
    let eff_bytes = save_doc(&mut doc);

    let mut eff_session =
        ViewerSourceSession::request_decrypting(eff_bytes.as_slice(), eff_bytes.len() as u64)
            .unwrap();
    let eff_err = eff_session
        .read_viewer_data(br#"{"kind":"document"}"#)
        .unwrap_err();
    assert_eq!(
        native_error_code(eff_err.as_ref()),
        Some(NativeErrorCode::UnsupportedFilter),
        "expected UnsupportedFilter for separate /EFF with EmbeddedFile, got: {eff_err}"
    );
}

#[test]
fn oversized_encrypted_pdf_returns_too_large_without_reading_body() {
    // Construct a virtual sparse file > MAX_ENCODED_PDF_BYTES whose header is
    // at offset 0 and whose xref/trailer (carrying /Encrypt) lives at the tail,
    // with a huge unreadable hole in the middle.
    struct OversizedEncryptedSource {
        header: Vec<u8>,
        tail_offset: u64,
        tail: Vec<u8>,
        total_len: u64,
    }

    impl ByteSource for OversizedEncryptedSource {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            let end = offset
                .checked_add(buffer.len() as u64)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "overflow"))?;
            if end > self.total_len {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
            }
            if end <= self.header.len() as u64 {
                buffer.copy_from_slice(&self.header[offset as usize..end as usize]);
                return Ok(());
            }
            if offset >= self.tail_offset {
                let start = (offset - self.tail_offset) as usize;
                buffer.copy_from_slice(&self.tail[start..start + buffer.len()]);
                return Ok(());
            }
            // Any read spanning the virtual hole fails immediately to prove
            // the body was never touched.
            panic!("unexpected read of oversized encrypted body at {offset}..{end}");
        }

        fn copy_range(&self, _: u64, _: u64, _: &mut impl Write) -> io::Result<()> {
            panic!("unexpected copy_range on oversized encrypted PDF");
        }
    }

    let mut header = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    // Pad header window so Reader::new's initial header probe succeeds, while
    // any read into the body between header and tail panics.
    header.resize(4096, b' ');
    let tail_offset = MAX_ENCODED_PDF_BYTES as u64 + 65_536;
    // Pad the start of the tail window with 128 KiB of whitespace so the
    // 64 KiB tail probe never touches the 512 MiB unreadable body hole.
    let mut tail = vec![b' '; 128 * 1024];
    let obj1_off = tail_offset + tail.len() as u64;
    tail.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let obj2_off = tail_offset + tail.len() as u64;
    tail.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n");
    let obj3_off = tail_offset + tail.len() as u64;
    tail.extend_from_slice(b"3 0 obj\n<< /Filter /Standard /V 2 /R 3 /Length 128 >>\nendobj\n");
    let xref_off = tail_offset + tail.len() as u64;
    tail.extend_from_slice(
        format!(
            "xref\n0 4\n0000000000 65535 f \n{obj1_off:010} 00000 n \n{obj2_off:010} 00000 n \n{obj3_off:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R /Encrypt 3 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
        )
        .as_bytes(),
    );
    let total_len = tail_offset + tail.len() as u64;
    assert!(total_len > MAX_ENCODED_PDF_BYTES as u64);

    let source = OversizedEncryptedSource {
        header,
        tail_offset,
        tail,
        total_len,
    };

    let mut session = ViewerSourceSession::request_decrypting(source, total_len).unwrap();
    let err = session
        .read_viewer_data(br#"{"kind":"document"}"#)
        .unwrap_err();
    assert_eq!(
        native_error_code(err.as_ref()),
        Some(NativeErrorCode::TooLarge),
        "expected TooLarge for oversized encrypted PDF, got: {err}"
    );
}

#[test]
fn outline_and_metadata_queries_cover_rich_and_minimal_documents() {
    let mut rich_doc = build_rich_test_document(0);
    let rich_bytes = save_doc(&mut rich_doc);
    let mut session =
        ViewerSourceSession::persistent_decrypting(rich_bytes.as_slice(), rich_bytes.len() as u64)
            .unwrap();

    // Rich metadata check.
    let meta: Value =
        serde_json::from_slice(&session.read_viewer_data(br#"{"kind":"metadata"}"#).unwrap())
            .unwrap();
    assert_eq!(
        meta,
        json!({
            "kind": "metadata",
            "title": "EVB Reader Spec — Тест",
            "author": "EVB Authors",
            "subject": "PDF Reader Core",
            "keywords": "pdf, reader, wasm",
            "creator": "EVB Test Suite",
            "producer": "lopdf",
            "creationDate": "D:20260401120000Z",
            "modDate": "D:20260402130000Z",
            "pdfVersion": "1.7",
            "isEncrypted": false,
        })
    );

    // Rich nested outline check.
    let outline: Value =
        serde_json::from_slice(&session.read_viewer_data(br#"{"kind":"outline"}"#).unwrap())
            .unwrap();
    assert_eq!(outline["kind"], "outline");
    let items = outline["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["title"], "Chapter 1");
    assert_eq!(items[0]["pageIndex"], 0);
    let children = items[0]["items"].as_array().unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["title"], "Section 1.1");
    assert_eq!(children[0]["namedDest"], "sec11");
    assert_eq!(children[0]["pageIndex"], 1);
    assert_eq!(items[1]["title"], "Глава 2");
    assert_eq!(items[1]["pageIndex"], 1);

    // Minimal document with no /Info and no /Outlines.
    let mut minimal = Document::with_version("1.4");
    let pages_id = minimal.new_object_id();
    let page_id = minimal.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
    });
    minimal.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let cat_id = minimal.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    minimal.trailer.set("Root", cat_id);
    let mut min_bytes = save_doc(&mut minimal);
    assert!(min_bytes.starts_with(b"%PDF-"));
    min_bytes[5..8].copy_from_slice(b"1.4");

    let mut min_session =
        ViewerSourceSession::persistent_decrypting(min_bytes.as_slice(), min_bytes.len() as u64)
            .unwrap();
    let min_meta: Value = serde_json::from_slice(
        &min_session
            .read_viewer_data(br#"{"kind":"metadata"}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(min_meta["title"], Value::Null);
    assert_eq!(min_meta["author"], Value::Null);
    assert_eq!(min_meta["pdfVersion"], "1.4");
    assert_eq!(min_meta["isEncrypted"], false);

    let min_outline: Value = serde_json::from_slice(
        &min_session
            .read_viewer_data(br#"{"kind":"outline"}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(min_outline, json!({"kind": "outline", "items": []}));
}

#[test]
fn readonly_slice_flattens_ap_n_widget_states_opacity_and_norotate() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec()));

    // Normal stamp annotation with /AP /N stream, /CA 0.5, /BM /Multiply, and NoRotate flag (16) + Print (4).
    let ap_stream_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 50.into(), 20.into()],
        },
        b"0 0 50 20 re f".to_vec(),
    ));
    let stamp_annot = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![10.into(), 20.into(), 60.into(), 40.into()],
        "F" => 20, // Print (4) | NoRotate (16)
        "CA" => 0.5_f32,
        "BM" => "Multiply",
        "AP" => dictionary! { "N" => ap_stream_id },
    });

    // Checkbox widget with state dictionary /AP /N << /Yes ..., /Off ... >> and /AS /Yes.
    let yes_stream = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 12.into(), 12.into()],
        },
        b"0 0 12 12 re S".to_vec(),
    ));
    let off_stream = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 12.into(), 12.into()],
        },
        b"".to_vec(),
    ));
    let widget_annot = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Btn",
        "Rect" => vec![100.into(), 100.into(), 112.into(), 112.into()],
        "F" => 4,
        "AS" => "Yes",
        "AP" => dictionary! {
            "N" => dictionary! {
                "Yes" => yes_stream,
                "Off" => off_stream,
            }
        },
    });

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()],
        "Rotate" => 90,
        "Contents" => content_id,
        "Annots" => vec![stamp_annot.into(), widget_annot.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let pdf_bytes = save_doc(&mut doc);

    let mut session =
        ViewerSourceSession::request_decrypting(pdf_bytes.as_slice(), pdf_bytes.len() as u64)
            .unwrap();
    let slice = session
        .read_viewer_slice_with_prefix(1, br#"{"intent":"display","box":"view"}"#, 0)
        .unwrap();
    let sliced_doc = Document::load_mem(&slice).unwrap();
    let sliced_page_id = *sliced_doc.get_pages().get(&1).unwrap();
    let sliced_page = sliced_doc.get_dictionary(sliced_page_id).unwrap();

    // Flattened slice strips /Annots and paints both appearances via Form XObjects + ExtGState.
    assert!(sliced_page.get(b"Annots").is_err());
    let resources = sliced_page
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .or_else(|_| {
            sliced_doc.get_dictionary(
                sliced_page
                    .get(b"Resources")
                    .unwrap()
                    .as_reference()
                    .unwrap(),
            )
        })
        .unwrap();
    let xobjects = resources
        .get(b"XObject")
        .unwrap()
        .as_dict()
        .or_else(|_| {
            sliced_doc.get_dictionary(resources.get(b"XObject").unwrap().as_reference().unwrap())
        })
        .unwrap();
    assert!(
        xobjects.len() >= 2,
        "expected flattened Form XObjects for stamp + widget, got {}",
        xobjects.len()
    );
    let ext_gstate = resources
        .get(b"ExtGState")
        .unwrap()
        .as_dict()
        .or_else(|_| {
            sliced_doc.get_dictionary(resources.get(b"ExtGState").unwrap().as_reference().unwrap())
        })
        .unwrap();
    assert!(
        !ext_gstate.is_empty(),
        "expected ExtGState for /CA 0.5 and /BM /Multiply"
    );
    let content = sliced_doc.get_page_content(sliced_page_id);
    let content_str = String::from_utf8_lossy(&content);
    assert!(content_str.contains("Do"), "expected Do paint commands");
    assert!(content_str.contains("gs"), "expected gs ExtGState command");
}

#[test]
fn reader_request_runner_speaks_eppo_v6_for_op54_op55_close_and_rejects_other_ops() {
    let pdf_bytes = encrypt_v4_aes128(build_rich_test_document(0), "owner", "pass123");
    let host = RecordingHost::new(pdf_bytes);
    let runner = ReaderRequestRunner::new(host);

    // Op 54 document query with password under session 7.
    let req_doc = build_eppo_v6_request(
        OP_READ_VIEWER_DATA,
        1,
        7,
        &[],
        br#"{"kind":"document","password":"pass123"}"#,
    );
    let raw_resp = runner.execute_raw(&req_doc).unwrap();
    let (kind, body) = decode_framed_response(&raw_resp);
    assert_eq!(kind, RESPONSE_JSON);
    let doc_json: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(doc_json["pageCount"], 2);

    // Op 54 outline query reuses session 7 without re-sending password.
    let req_outline =
        build_eppo_v6_request(OP_READ_VIEWER_DATA, 1, 7, &[], br#"{"kind":"outline"}"#);
    let raw_outline = runner.execute_raw(&req_outline).unwrap();
    let (kind, body) = decode_framed_response(&raw_outline);
    assert_eq!(kind, RESPONSE_JSON);
    let outline_json: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(outline_json["items"].as_array().unwrap().len(), 2);

    // Op 55 slice query reuses session 7 without re-sending password.
    let req_slice = build_eppo_v6_request(
        OP_READ_VIEWER_SLICE,
        1,
        7,
        &[1],
        br#"{"intent":"display","box":"view"}"#,
    );
    let raw_slice = runner.execute_raw(&req_slice).unwrap();
    let (kind, slice_pdf) = decode_framed_response(&raw_slice);
    assert_eq!(kind, RESPONSE_VIEWER_SLICE);
    let parsed = Document::load_mem(slice_pdf).unwrap();
    assert_eq!(parsed.get_pages().len(), 1);

    // Explicit session close: op 54, session 7, 0 sources, 0 pages, "close".
    let req_close = build_eppo_v6_request(OP_READ_VIEWER_DATA, 0, 7, &[], b"close");
    let raw_close = runner.execute_raw(&req_close).unwrap();
    let (kind, body) = decode_framed_response(&raw_close);
    assert_eq!(kind, RESPONSE_JSON);
    assert_eq!(body, b"{}");

    // After closing session 7, querying without password must ask for password again.
    let req_after_close =
        build_eppo_v6_request(OP_READ_VIEWER_DATA, 1, 7, &[], br#"{"kind":"document"}"#);
    let err = runner.execute_raw(&req_after_close).unwrap_err();
    assert_eq!(
        native_error_code(err.as_ref()),
        Some(NativeErrorCode::NeedsPassword)
    );

    // Non-viewer op (e.g., op 1 = delete pages) is refused as InvalidRequest.
    let req_bad_op = build_eppo_v6_request(1, 1, 0, &[1], b"");
    let bad_err = runner.execute_raw(&req_bad_op).unwrap_err();
    assert_eq!(
        native_error_code(bad_err.as_ref()),
        Some(NativeErrorCode::InvalidRequest)
    );
}
