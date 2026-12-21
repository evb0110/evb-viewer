//! Desktop path wrapper and tests for PDF decryption; core ISO 32000-1/2
//! bounded decryption and L-02 preflight live in `evb_pdf_reader::decrypt`.
#[cfg(test)]
use evb_native_support::output::{AtomicOutput, ValidatedInputFiles};
pub(crate) use evb_pdf_reader::decrypt::decrypt_source_to_sink;
#[cfg(test)]
pub(crate) use evb_pdf_reader::decrypt::{
    opened_report, prepare_decrypted_document_for_save, DecryptOutcome, DecryptOutcomeReport,
    DECRYPT_OUTCOME_FORMAT, DECRYPT_OUTCOME_SCHEMA_VERSION,
};

#[cfg(test)]
use super::*;

#[cfg(test)]
const DECRYPT_OUTCOME_SIDECAR_SUFFIX: &str = ".decrypt.json";

#[cfg(test)]
pub(crate) fn decrypt_outcome_sidecar_path(output_path: &Path) -> PathBuf {
    let file_name = match output_path.file_name() {
        Some(name) => format!("{}{DECRYPT_OUTCOME_SIDECAR_SUFFIX}", name.to_string_lossy()),
        None => format!("output{DECRYPT_OUTCOME_SIDECAR_SUFFIX}"),
    };
    output_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(file_name)
}

#[cfg(test)]
fn input_exceeds_ceiling(path: &Path) -> Result<bool> {
    let length = fs::metadata(path)
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?
        .len();
    Ok(length > MAX_ENCODED_PDF_BYTES as u64)
}

#[cfg(test)]
fn write_outcome_sidecar(output_path: &Path, report: &DecryptOutcomeReport) -> Result<()> {
    let mut output = AtomicOutput::create(&decrypt_outcome_sidecar_path(output_path))
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    serde_json::to_writer(
        output
            .file_mut()
            .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?,
        report,
    )?;
    output
        .publish()
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn write_decrypted_pdf_with_password(
    input_path: &Path,
    output_path: &Path,
    password: Option<&str>,
) -> Result<()> {
    let _validated_input = ValidatedInputFiles::open(&[input_path.to_path_buf()], output_path)?;

    if input_exceeds_ceiling(input_path)? {
        if path_has_encryption_entry(input_path)? {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "Encrypted PDF input exceeds the {}-byte admission ceiling and cannot be decrypted by the bounded reader",
                    MAX_ENCODED_PDF_BYTES
                ),
            ));
        }
        return write_outcome_sidecar(output_path, &opened_report());
    }

    let bytes = read_file_bounded(input_path, MAX_ENCODED_PDF_BYTES, "PDF input")
        .map_err(|error| Box::new(error) as Box<dyn Error>)?;
    let mut document = load_pdf_bytes_bounded(&bytes, Some(password.unwrap_or("")))?;
    if document.is_encrypted() {
        return Err(domain_error(
            NativeErrorCode::NeedsPassword,
            "The encrypted PDF requires the correct password",
        ));
    }
    if !document.was_encrypted() {
        return write_outcome_sidecar(output_path, &opened_report());
    }

    prepare_decrypted_document_for_save(&bytes, &mut document)?;
    let revision = document
        .encryption_state
        .as_ref()
        .map(|state| state.revision());
    let mut staged = AtomicOutput::create(output_path)
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    document
        .save_to(
            staged
                .file_mut()
                .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?,
        )
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    staged
        .publish_if_unchanged()
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    let report = DecryptOutcomeReport {
        format: DECRYPT_OUTCOME_FORMAT.to_string(),
        schema_version: DECRYPT_OUTCOME_SCHEMA_VERSION,
        outcome: DecryptOutcome::Rewritten,
        was_encrypted: true,
        revision,
    };
    if let Err(error) = write_outcome_sidecar(output_path, &report) {
        let _ = fs::remove_file(output_path);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_report_fixture_round_trips_and_rejects_unknown_fields() {
        let source = include_str!("../../protocol-fixtures/pdf-page-ops-decrypt.json");
        let parsed: DecryptOutcomeReport = serde_json::from_str(source).unwrap();
        assert_eq!(parsed.format, DECRYPT_OUTCOME_FORMAT);
        assert_eq!(parsed.schema_version, DECRYPT_OUTCOME_SCHEMA_VERSION);
        assert_eq!(parsed.outcome, DecryptOutcome::Rewritten);
        assert_eq!(parsed.revision, Some(6));

        let with_unknown = source.replacen("{", r#"{"unknownField":true,"#, 1);
        assert!(serde_json::from_str::<DecryptOutcomeReport>(&with_unknown).is_err());
    }

    #[test]
    fn outcome_report_accepts_the_opened_variant() {
        let report: DecryptOutcomeReport = serde_json::from_str(
            r#"{"format":"evb-pdf-decrypt","schemaVersion":1,"outcome":"opened","wasEncrypted":false,"revision":null}"#,
        )
        .unwrap();
        assert_eq!(report.outcome, DecryptOutcome::Opened);
        assert!(!report.was_encrypted);
    }

    #[test]
    fn outcome_sidecar_is_derived_from_the_output_path() {
        assert_eq!(
            decrypt_outcome_sidecar_path(Path::new("/tmp/work/decrypted.pdf")),
            PathBuf::from("/tmp/work/decrypted.pdf.decrypt.json")
        );
    }

    /// MuPDF writes `/Encrypt` directly in the trailer. User password "test",
    /// owner password "reader".
    #[test]
    fn a_direct_encrypt_dictionary_accepts_only_its_passwords() {
        let pdf = include_bytes!("../fixtures/direct-encrypt.pdf");
        let decrypt = |password| {
            let mut sink = Vec::new();
            decrypt_source_to_sink(pdf.as_slice(), pdf.len() as u64, password, &mut sink)
                .map(|report| (report.outcome, sink))
        };
        for password in ["test", "reader"] {
            let (outcome, plain) = decrypt(Some(password)).unwrap();
            assert_eq!(outcome, DecryptOutcome::Rewritten, "{password}");
            let document = Document::load_mem(&plain).unwrap();
            assert!(!document.trailer.has(b"Encrypt"), "{password}");
            assert_eq!(document.get_pages().len(), 2, "{password}");
        }
        for password in [Some("Test"), Some(""), None] {
            assert_eq!(
                decrypt(password)
                    .unwrap_err()
                    .downcast_ref::<NativeError>()
                    .unwrap()
                    .code,
                NativeErrorCode::NeedsPassword,
                "{password:?}"
            );
        }
    }

    #[test]
    fn decrypt_source_to_sink_opens_plaintext_with_encrypt_comment_without_reading_body_stream() {
        use std::cell::Cell;

        struct TrackingByteSource<'a> {
            bytes: &'a [u8],
            bytes_read: Cell<usize>,
        }

        impl ByteSource for TrackingByteSource<'_> {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                self.bytes_read.set(self.bytes_read.get() + buffer.len());
                self.bytes.read_at(offset, buffer)
            }

            fn copy_range(
                &self,
                offset: u64,
                len: u64,
                output: &mut impl Write,
            ) -> std::io::Result<()> {
                self.bytes.copy_range(offset, len, output)
            }
        }

        let mut pdf = b"%PDF-1.7\n%\xf0\xf1\xf2\xf3\n".to_vec();
        let o1 = pdf.len();
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        let o2 = pdf.len();
        pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
        let o3 = pdf.len();
        pdf.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << >> /MediaBox [0 0 200 200] /Contents 4 0 R >>\nendobj\n",
        );
        let o4 = pdf.len();
        let mut stream_body = b"% /Encrypt 99 0 R\n".to_vec();
        stream_body.resize(512 * 1024, b' ');
        pdf.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", stream_body.len()).as_bytes(),
        );
        pdf.extend_from_slice(&stream_body);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        let xref = pdf.len();
        pdf.extend_from_slice(
            format!(
                "xref\n0 5\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n{o3:010} 00000 n \n{o4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let source = TrackingByteSource {
            bytes: &pdf,
            bytes_read: Cell::new(0),
        };
        let mut sink = Vec::new();
        let report = decrypt_source_to_sink(&source, pdf.len() as u64, None, &mut sink).unwrap();
        assert_eq!(report.outcome, DecryptOutcome::Opened);
        assert!(!report.was_encrypted);
        assert_eq!(report.revision, None);
        assert!(sink.is_empty(), "plaintext open must not write to sink");
        assert!(
            source.bytes_read.get() < 128 * 1024,
            "plaintext open must not allocate or read the full 512 KiB stream (read {} bytes)",
            source.bytes_read.get()
        );
    }

    #[test]
    fn decrypt_refuses_v4_rc4_streams_with_indirect_crypt_filter() {
        use lopdf::encryption::crypt_filters::{CryptFilter, Rc4CryptFilter};
        use lopdf::{EncryptionState, EncryptionVersion, Permissions};

        #[derive(Clone, Copy)]
        enum IndirectFilterShape {
            IndirectName,
            ArrayWithIndirectName,
            IndirectArray,
        }

        for (label, shape) in [
            ("indirect-name", IndirectFilterShape::IndirectName),
            (
                "array-with-indirect-name",
                IndirectFilterShape::ArrayWithIndirectName,
            ),
            ("indirect-array", IndirectFilterShape::IndirectArray),
        ] {
            let mut document = Document::with_version("1.5");
            document.trailer.set(
                "ID",
                Object::Array(vec![
                    Object::String((1u8..=16).collect(), StringFormat::Literal),
                    Object::String((1u8..=16).rev().collect(), StringFormat::Literal),
                ]),
            );
            let crypt_name_id = document.add_object(Object::Name(b"Crypt".to_vec()));
            let crypt_array_id =
                document.add_object(Object::Array(vec![Object::Name(b"Crypt".to_vec())]));
            let content_id = document.add_object(Stream::new(
                dictionary! {
                    "Filter" => "Crypt",
                    "DecodeParms" => dictionary! { "Name" => "Identity" },
                },
                b"BT /F1 12 Tf (PLAINTEXT STREAM) Tj ET".to_vec(),
            ));
            let pages_id = document.new_object_id();
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
                "Resources" => dictionary! {},
                "Contents" => content_id,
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

            let mut crypt_filters = BTreeMap::new();
            crypt_filters.insert(
                b"StdCF".to_vec(),
                std::sync::Arc::new(Rc4CryptFilter) as std::sync::Arc<dyn CryptFilter>,
            );
            let state = EncryptionState::try_from(EncryptionVersion::V4 {
                document: &document,
                encrypt_metadata: true,
                crypt_filters,
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password: "owner-secret",
                user_password: "user-secret",
                permissions: Permissions::all(),
            })
            .unwrap();
            document.encrypt(&state).unwrap();

            let filter_value = match shape {
                IndirectFilterShape::IndirectName => Object::Reference(crypt_name_id),
                IndirectFilterShape::ArrayWithIndirectName => {
                    Object::Array(vec![Object::Reference(crypt_name_id)])
                }
                IndirectFilterShape::IndirectArray => Object::Reference(crypt_array_id),
            };
            document
                .get_object_mut(content_id)
                .unwrap()
                .as_stream_mut()
                .unwrap()
                .dict
                .set("Filter", filter_value);

            let mut encrypted = Vec::new();
            document.save_to(&mut encrypted).unwrap();

            let mut sink = Vec::new();
            let err = decrypt_source_to_sink(
                encrypted.as_slice(),
                encrypted.len() as u64,
                Some("user-secret"),
                &mut sink,
            )
            .expect_err("V4 RC4 indirect /Crypt filter must be refused");
            assert_eq!(
                err.downcast_ref::<NativeError>().unwrap().code,
                NativeErrorCode::UnsupportedFilter,
                "{label}"
            );
            assert!(sink.is_empty(), "{label} must not publish corrupted bytes");
        }
    }
}
