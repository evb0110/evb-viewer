//! Standard ISO 32000-1/2 bounded PDF decryption and L-02 crypt-filter
//! preflight shared by `evb-pdf-reader` and `evb-pdf-page-ops`.
use crate::load_policy::{load_pdf_bytes_bounded, read_encrypt_eff_filter, MAX_ENCODED_PDF_BYTES};
use crate::pdf_source::{ByteSource, SourcePdf};
use crate::pdf_writer::BoundedPdfWriter;
use crate::types::{domain_error, io_domain_error, Result};
use evb_pdf_wasm_support::wasm_request_allocation::WASM_MAX_BUFFER_BYTES;
use evb_pdf_wasm_support::NativeErrorCode;
use lopdf::{Dictionary, Document, Object};
use serde::{Deserialize, Serialize};
use std::io::Write;

pub const DECRYPT_OUTCOME_FORMAT: &str = "evb-pdf-decrypt";
pub const DECRYPT_OUTCOME_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DecryptOutcome {
    Opened,
    Rewritten,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecryptOutcomeReport {
    pub format: String,
    pub schema_version: u32,
    pub outcome: DecryptOutcome,
    pub was_encrypted: bool,
    pub revision: Option<i64>,
}

/// Refuses V4/V5 encrypted documents whose `/StmF` or `/StrF` names a filter
/// other than `/Identity` that `/CF` does not declare with a supported cipher
/// (L-02 part a; lopdf 0.47 would silently fall back to RC4).
pub fn preflight_declared_default_crypt_filters(document: &Document) -> Result<()> {
    let Some(state) = document.encryption_state.as_ref() else {
        return Ok(());
    };
    if state.version() < 4 {
        return Ok(());
    }
    fn effective_filter(name: &[u8]) -> &[u8] {
        if name.is_empty() {
            b"Identity"
        } else {
            name
        }
    }
    let stm_f = effective_filter(state.default_stream_filter());
    let str_f = effective_filter(state.default_string_filter());
    for (role, filter_name) in [("StmF", stm_f), ("StrF", str_f)] {
        if filter_name != b"Identity" && !state.crypt_filters().contains_key(filter_name) {
            return Err(domain_error(
                NativeErrorCode::UnsupportedFilter,
                format!(
                    "The encrypted PDF names an undefined /{role} crypt filter: {}",
                    String::from_utf8_lossy(filter_name)
                ),
            ));
        }
    }
    Ok(())
}

/// Refuses V4/V5 encrypted documents whose crypt-filter setup lopdf 0.47 does
/// not implement accurately (L-02):
/// (a) `/StmF` or `/StrF` names a filter other than `/Identity` that `/CF`
///     does not declare with a supported cipher (lopdf would silently fall back
///     to RC4), or
/// (b) `/EFF` is present, differs from `/StmF`, and the document has embedded
///     file streams (lopdf ignores `/EFF` and decrypts them with `/StmF`).
pub fn preflight_decrypted_crypt_filters(bytes: &[u8], document: &Document) -> Result<()> {
    preflight_declared_default_crypt_filters(document)?;
    let Some(state) = document.encryption_state.as_ref() else {
        return Ok(());
    };
    if state.version() < 4 {
        return Ok(());
    }
    let stm_f = if state.default_stream_filter().is_empty() {
        b"Identity".as_slice()
    } else {
        state.default_stream_filter()
    };
    if let Some(eff) = read_encrypt_eff_filter(bytes, document) {
        if eff.as_slice() != stm_f && document_has_embedded_file_streams(document) {
            return Err(domain_error(
                NativeErrorCode::UnsupportedFilter,
                format!(
                    "The encrypted PDF uses a separate /EFF crypt filter ({}) for embedded files, which is not supported",
                    String::from_utf8_lossy(&eff)
                ),
            ));
        }
    }
    Ok(())
}

fn document_has_embedded_file_streams(document: &Document) -> bool {
    let mut stack: Vec<&Object> = document.objects.values().collect();
    stack.extend(document.trailer.iter().map(|(_, value)| value));
    while let Some(object) = stack.pop() {
        match object {
            Object::Stream(stream) => {
                if stream.dict.has_type(b"EmbeddedFile")
                    || dictionary_has_embedded_file_stream(document, &stream.dict)
                {
                    return true;
                }
                for (_, value) in stream.dict.iter() {
                    if matches!(value, Object::Dictionary(_) | Object::Array(_)) {
                        stack.push(value);
                    }
                }
            }
            Object::Dictionary(dict) => {
                if dictionary_has_embedded_file_stream(document, dict) {
                    return true;
                }
                for (_, value) in dict.iter() {
                    if matches!(value, Object::Dictionary(_) | Object::Array(_)) {
                        stack.push(value);
                    }
                }
            }
            Object::Array(items) => {
                for item in items {
                    if matches!(item, Object::Dictionary(_) | Object::Array(_)) {
                        stack.push(item);
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn dictionary_has_embedded_file_stream(document: &Document, dict: &Dictionary) -> bool {
    let Ok(ef_value) = dict.get(b"EF") else {
        return false;
    };
    let Ok((_, Object::Dictionary(ef_dict))) = document.dereference(ef_value) else {
        return false;
    };
    ef_dict
        .iter()
        .any(|(_, target)| matches!(document.dereference(target), Ok((_, Object::Stream(_)))))
}

pub fn prepare_decrypted_document_for_save(bytes: &[u8], document: &mut Document) -> Result<()> {
    preflight_decrypted_crypt_filters(bytes, document)?;
    // Recompute max_id from the objects that save_to will actually emit so
    // classic trailers and xref streams both publish an exact /Size (L-79).
    document.max_id = document
        .objects
        .iter()
        .filter(|(_, object)| {
            !matches!(object.type_name(), Ok(b"ObjStm" | b"XRef" | b"Linearized"))
        })
        .map(|(&(id, _), _)| id)
        .max()
        .unwrap_or(0);
    Ok(())
}

pub fn opened_report() -> DecryptOutcomeReport {
    DecryptOutcomeReport {
        format: DECRYPT_OUTCOME_FORMAT.to_string(),
        schema_version: DECRYPT_OUTCOME_SCHEMA_VERSION,
        outcome: DecryptOutcome::Opened,
        was_encrypted: false,
        revision: None,
    }
}

/// Decrypts an encrypted positional source into an in-memory plaintext PDF
/// buffer bounded by `MAX_ENCODED_PDF_BYTES` on input and `WASM_MAX_BUFFER_BYTES`
/// on output. Returns `Ok(Some(plaintext_bytes))` when encrypted and decrypted,
/// or `Ok(None)` if the loaded document turned out not to be encrypted.
pub fn decrypt_source_to_vec<S: ByteSource + ?Sized>(
    source: &S,
    len: u64,
    password: Option<&str>,
) -> Result<Option<Vec<u8>>> {
    if len > MAX_ENCODED_PDF_BYTES as u64 {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "Encrypted PDF input exceeds the {MAX_ENCODED_PDF_BYTES}-byte admission ceiling and cannot be decrypted by the bounded reader"
            ),
        ));
    }
    let len_usize = usize::try_from(len).map_err(|_| {
        domain_error(
            NativeErrorCode::TooLarge,
            "Encrypted PDF input exceeds addressable memory",
        )
    })?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len_usize).map_err(|_| {
        domain_error(
            NativeErrorCode::TooLarge,
            "PDF input exceeds available memory",
        )
    })?;
    bytes.resize(len_usize, 0);
    source.read_at(0, &mut bytes).map_err(io_domain_error)?;
    let mut document = load_pdf_bytes_bounded(&bytes, Some(password.unwrap_or("")))?;
    if document.is_encrypted() {
        return Err(domain_error(
            NativeErrorCode::NeedsPassword,
            "The encrypted PDF requires the correct password",
        ));
    }
    if !document.was_encrypted() {
        return Ok(None);
    }
    prepare_decrypted_document_for_save(&bytes, &mut document)?;
    let max_output = MAX_ENCODED_PDF_BYTES.min(WASM_MAX_BUFFER_BYTES);
    let mut out = BoundedPdfWriter::new(max_output);
    let result = document.save_to(&mut out);
    if out.limit_exceeded {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Decrypted PDF output exceeds the admission ceiling",
        ));
    }
    result.map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    Ok(Some(out.bytes))
}

/// Decrypts a file-backed source into `sink`, returning the `DecryptOutcomeReport`.
/// An unencrypted input reports `opened` without touching `sink` or allocating
/// the whole document buffer.
pub fn decrypt_source_to_sink<S: ByteSource, W: Write>(
    source: S,
    len: u64,
    password: Option<&str>,
    sink: &mut W,
) -> Result<DecryptOutcomeReport> {
    if SourcePdf::trailer_encrypt_entry(&source, len)?.is_none() {
        return Ok(opened_report());
    }
    if len > MAX_ENCODED_PDF_BYTES as u64 {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "Encrypted PDF input exceeds the {MAX_ENCODED_PDF_BYTES}-byte admission ceiling and cannot be decrypted by the bounded reader"
            ),
        ));
    }
    let len_usize = usize::try_from(len)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len_usize).map_err(|_| {
        domain_error(
            NativeErrorCode::TooLarge,
            "PDF input exceeds available memory",
        )
    })?;
    bytes.resize(len_usize, 0);
    source.read_at(0, &mut bytes).map_err(io_domain_error)?;
    let mut document = load_pdf_bytes_bounded(&bytes, Some(password.unwrap_or("")))?;
    if document.is_encrypted() {
        return Err(domain_error(
            NativeErrorCode::NeedsPassword,
            "The encrypted PDF requires the correct password",
        ));
    }
    if !document.was_encrypted() {
        return Ok(opened_report());
    }
    prepare_decrypted_document_for_save(&bytes, &mut document)?;
    let revision = document
        .encryption_state
        .as_ref()
        .map(|state| state.revision());
    document
        .save_to(sink)
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    sink.flush()
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    Ok(DecryptOutcomeReport {
        format: DECRYPT_OUTCOME_FORMAT.to_string(),
        schema_version: DECRYPT_OUTCOME_SCHEMA_VERSION,
        outcome: DecryptOutcome::Rewritten,
        was_encrypted: true,
        revision,
    })
}
