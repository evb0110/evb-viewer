use super::*;

pub(crate) const PAGE_OP_MAX_BUFFER_BYTES: usize =
    evb_native_support::wasm_request_allocation::WASM_MAX_BUFFER_BYTES;

pub(crate) fn page_op_output_limit() -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::TooLarge,
        "Page-op output exceeds the admission ceiling",
    )
}

#[cfg(test)]
pub(crate) struct PageMutationBytes {
    pub(crate) data: Vec<u8>,
    pub(crate) page_count: u32,
}

pub(crate) use evb_pdf_reader::pdf_writer::BoundedPdfWriter;

#[cfg(test)]
pub(crate) fn load_browser_pdf(data: &[u8]) -> Result<Document> {
    let document = load_pdf_bytes(data)?;
    assert_plaintext_base(
        &document,
        "Encrypted PDFs are not supported by native page ops",
    )?;
    Ok(document)
}

/// Bytes a writer returns (a whole PDF or an appended revision) with its JSON report.
pub(crate) struct ReportedBytes {
    pub(crate) data: Vec<u8>,
    pub(crate) page_count: u32,
    pub(crate) report: Vec<u8>,
}

/// A document as the base of an appended revision, read through its
/// cross-reference index, with the source that reads the streams it leaves unread.
pub(crate) fn incremental_from_bytes(
    data: &[u8],
) -> Result<(SourcePdf<&[u8]>, IncrementalDocument)> {
    if data.len() > PAGE_OP_MAX_BUFFER_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Page-op input exceeds the input admission ceiling",
        ));
    }
    let classify = |error| classify_pdf_load_error(error, "Failed to parse PDF structure");
    let mut source =
        SourcePdf::open_append_base(data, u64::try_from(data.len())?).map_err(classify)?;
    let base = source.take_append_base().map_err(classify)?;
    Ok((source, base))
}

/// The revision an appending pass writes, validated before publishing.
pub(crate) fn appended_revision_bytes(incremental: &mut IncrementalDocument) -> Result<Vec<u8>> {
    let revision = build_incremental_revision(incremental)?;
    validate_incremental_append_bytes(
        &revision,
        incremental.previous_len(),
        incremental.previous_xref_start(),
        &collect_incremental_append_object_ids(incremental),
    )?;
    Ok(revision)
}

/// Decrypts an encrypted PDF into plaintext bytes.
#[cfg(test)]
pub(crate) fn decrypt_browser_pdf_bytes(data: &[u8], password: &[u8]) -> Result<PageMutationBytes> {
    let password =
        std::str::from_utf8(password).map_err(|_| "PDF password must be UTF-8 text")?;
    // An empty password is an empty-password attempt: lopdf then fails with
    // InvalidPassword instead of returning a partially-loaded document, so the
    // classification below reports needs-password.
    let mut document = load_pdf_bytes_with_password(data, Some(password))?;
    if document.was_encrypted() {
        let page_count = u32::try_from(document.get_pages().len())
            .map_err(|_| "Decrypted PDF page count exceeds u32")?;
        let data = save_document_to_bytes(&mut document)?;
        Ok(PageMutationBytes { data, page_count })
    } else if document.is_encrypted() {
        Err(domain_error(
            NativeErrorCode::NeedsPassword,
            "The supplied password was not accepted by the encrypted PDF",
        ))
    } else {
        Ok(PageMutationBytes {
            data: data.to_vec(),
            page_count: 0,
        })
    }
}

pub(crate) fn save_document_to_bytes(document: &mut Document) -> Result<Vec<u8>> {
    save_document_to_bytes_with_limit(document, PAGE_OP_MAX_BUFFER_BYTES)
}

pub(crate) fn save_document_to_bytes_with_limit(
    document: &mut Document,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let mut output = BoundedPdfWriter::new(max_bytes);
    let result = document.save_to(&mut output);
    if output.limit_exceeded {
        return Err(page_op_output_limit());
    }
    result?;
    Ok(output.bytes)
}

#[cfg(test)]
pub(crate) fn write_bounded_pdf_bytes<T>(
    write: impl FnOnce(BoundedPdfWriter) -> Result<(T, BoundedPdfWriter)>,
) -> Result<(T, Vec<u8>)> {
    let writer = BoundedPdfWriter::new(PAGE_OP_MAX_BUFFER_BYTES);
    match write(writer) {
        Ok((meta, output)) => Ok((meta, output.bytes)),
        Err(error) => {
            if error
                .to_string()
                .contains("Page-op WASM output limit exceeded")
            {
                Err(page_op_output_limit())
            } else {
                Err(error)
            }
        }
    }
}

pub(crate) fn page_count(document: &Document) -> u32 {
    document.get_pages().len() as u32
}

#[cfg(test)]
pub(crate) fn get_browser_page_geometry(
    document: &Document,
    page_number: u32,
) -> Result<PageGeometry> {
    get_page_geometry(document, page_number)
}

#[cfg(test)]
pub(crate) fn get_browser_page_geometry_from_bytes(
    data: &[u8],
    page_number: u32,
) -> Result<PageGeometry> {
    if data.len() > PAGE_OP_MAX_BUFFER_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Page-op input exceeds the input admission ceiling",
        ));
    }
    get_page_geometry_from_source(data, u64::try_from(data.len())?, page_number)
}
