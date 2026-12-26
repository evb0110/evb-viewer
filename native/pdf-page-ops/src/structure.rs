//! Whole-document operations over immutable inputs. Only output-producing
//! operations write to the sink. The caller owns publication of that sink.
use crate::{
    check_page_count_ceiling, domain_error, io_domain_error, load_policy::*, lookup_real_spelling,
    open_append_base_index, parse_complete_content_with_inline_images, path_index, path_key,
    ByteSource, NativeError, NativeErrorCode, PageTreeResolver, Reader, Result, SourcePdf,
    TargetedLoader,
};
use evb_pdf_reader::{
    pdf_source::{decimal, RangeCacheSource},
    types::{PdfObjectSource, PAGE_TREE_DEPTH_LIMIT},
};
use flate2::{write::ZlibEncoder, Compression, Decompress, FlushDecompress, Status};
use lopdf::{xref::XrefEntry, Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

mod pages;
mod recovery;
mod write;
pub(crate) use write::write_packed_document;

type Reals = std::collections::HashMap<ObjectId, crate::RealSpellings>;
const MAX_EAGER_BYTES: u64 = MAX_ENCODED_PDF_BYTES as u64;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "bindings", ts(rename = "StructureOperation"))]
pub enum Operation {
    Check,
    PageCount,
    Rewrite,
    ConformanceRepair,
    LosslessRewrite,
    StrictLosslessRewrite,
    VerifyLosslessEquivalence,
    OptimizeRewrite {
        recompress: bool,
    },
    AssemblePages {
        primary: Option<usize>,
        selections: Vec<Selection>,
        coalesce: bool,
    },
    Rotate {
        rotations: Vec<Rotation>,
    },
    /// Every requested "number generation R" must resolve to a non-null object.
    Inspect {
        objects: Vec<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "bindings", ts(rename = "StructureSelection"))]
pub struct Selection {
    pub input: usize,
    pub range: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "bindings", ts(rename = "StructureRotation"))]
pub struct Rotation {
    pub degrees: u16,
    pub range: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "bindings", ts(rename = "StructureReport"))]
pub struct Report {
    pub page_count: u32,
    pub warnings: Vec<String>,
    // A repair that may lack pages of the file it was made from: the file is
    // cut off, or its page tree names more pages than it has.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pages_missing: bool,
}

pub fn execute(operation: &Operation, inputs: &[&[u8]], output: &mut impl Write) -> Result<Report> {
    let sources: Vec<(&[u8], u64)> = inputs
        .iter()
        .map(|bytes| (*bytes, bytes.len() as u64))
        .collect();
    execute_sources(operation, &sources, output)
}

pub fn execute_sources<S: ByteSource>(
    operation: &Operation,
    inputs: &[(S, u64)],
    output: &mut impl Write,
) -> Result<Report> {
    match operation {
        Operation::PageCount => {
            let [(source, len)] = inputs else {
                return Err("Expected one PDF input".into());
            };
            page_count(source, *len)
        }
        Operation::Check => {
            let [(source, len)] = inputs else {
                return Err("Expected one PDF input".into());
            };
            check_and_inspect(source, *len, &[])
        }
        Operation::Inspect { objects } => {
            let [(source, len)] = inputs else {
                return Err("Expected one PDF input".into());
            };
            check_and_inspect(source, *len, objects)
        }
        Operation::AssemblePages {
            primary,
            selections,
            coalesce,
        } => assemble_sources(inputs, *primary, selections, *coalesce, output),
        Operation::LosslessRewrite | Operation::OptimizeRewrite { .. } => {
            execute_rewrite_modern(operation, inputs, output)
        }
        Operation::StrictLosslessRewrite => execute_strict_lossless_rewrite(inputs, output),
        Operation::VerifyLosslessEquivalence => execute_verify_lossless_equivalence(inputs),
        Operation::Rotate { .. } | Operation::Rewrite => {
            execute_classic_indexed(operation, inputs, output)
        }
        _ => execute_mutating(operation, inputs, output),
    }
}

fn too_large(len: u64) -> Box<dyn std::error::Error> {
    domain_error(
        NativeErrorCode::TooLarge,
        format!(
            "Encoded PDF input ({len} bytes) exceeds the {MAX_ENCODED_PDF_BYTES}-byte admission ceiling"
        ),
    )
}

fn too_large_stream(len: u64) -> Box<dyn std::error::Error> {
    domain_error(
        NativeErrorCode::TooLarge,
        format!(
            "Encoded PDF stream ({len} bytes) exceeds the {MAX_ENCODED_PDF_BYTES}-byte admission ceiling"
        ),
    )
}

fn ensure_eager_len(len: u64) -> Result<usize> {
    if len > MAX_EAGER_BYTES {
        return Err(too_large(len));
    }
    usize::try_from(len).map_err(|_| too_large(len))
}

fn read_eager<S: ByteSource>(source: &S, len: u64) -> Result<Vec<u8>> {
    let size = ensure_eager_len(len)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|error| domain_error(NativeErrorCode::TooLarge, error.to_string()))?;
    bytes.resize(size, 0);
    if size > 0 {
        source.read_at(0, &mut bytes).map_err(io_domain_error)?;
    }
    Ok(bytes)
}

fn is_encrypted_trailer(trailer: &Dictionary) -> bool {
    trailer
        .get(b"Encrypt")
        .is_ok_and(|value| !matches!(value, Object::Null))
}

fn encrypted_error() -> Box<dyn std::error::Error> {
    domain_error(
        NativeErrorCode::Encrypted,
        "Encrypted PDF requires a password",
    )
}

fn no_pages_error() -> Box<dyn std::error::Error> {
    domain_error(NativeErrorCode::NoPages, "PDF has no pages")
}

fn is_terminal_native_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<NativeError>().is_some_and(|e| {
        matches!(
            e.code,
            NativeErrorCode::Encrypted
                | NativeErrorCode::NeedsPassword
                | NativeErrorCode::TooLarge
                | NativeErrorCode::NoPages
                | NativeErrorCode::Io
        )
    })
}

fn page_count_indexed<S: ByteSource>(source: &S, len: u64) -> Result<u32> {
    let cached = RangeCacheSource::new(source);
    let reader = Reader::new(&cached, len)?;
    let index = reader.index()?;
    let mut target = TargetedLoader::new(&reader, &index);
    // A read may authenticate the empty user password. Mutations still
    // require a plaintext base, even when the reader can open it.
    let document = if is_encrypted_trailer(&target.document.trailer) {
        let doc = load_pdf_bytes_bounded(&read_eager(source, len)?, Some(""))?;
        if doc.is_encrypted() {
            return Err(domain_error(
                NativeErrorCode::NeedsPassword,
                "The encrypted PDF requires a password",
            ));
        }
        doc
    } else {
        // A count query has the same semantics as qpdf --show-npages.
        // Do not descend into malformed leaves or load every page of a book.
        // Inspection and editing separately validate the reachable tree.
        let catalog = target.document.trailer.get(b"Root")?.as_reference()?;
        target.ensure_object(catalog)?;
        let pages = target.document.catalog()?.get(b"Pages")?.as_reference()?;
        target.ensure_object(pages)?;
        if let Ok(count) = target
            .document
            .get_dictionary(pages)?
            .get(b"Count")?
            .as_reference()
        {
            target.ensure_object(count)?;
        }
        target.document
    };
    let count = PageTreeResolver::new(&document)?.page_count();
    if count == 0 {
        return Err(no_pages_error());
    }
    check_page_count_ceiling(count as usize)?;
    Ok(count)
}

fn page_count<S: ByteSource>(source: &S, len: u64) -> Result<Report> {
    match page_count_indexed(source, len) {
        Ok(page_count) => Ok(Report {
            page_count,
            warnings: Vec::new(),
            pages_missing: false,
        }),
        Err(error) if is_terminal_native_error(error.as_ref()) || len > MAX_EAGER_BYTES => {
            Err(error)
        }
        Err(_) => {
            let bytes = read_eager(source, len)?;
            let mut warnings = Vec::new();
            let (_, pages) = load(&bytes, &mut warnings)?;
            Ok(Report {
                page_count: u32::try_from(pages.len())?,
                warnings,
                pages_missing: false,
            })
        }
    }
}

fn check_and_inspect<S: ByteSource>(source: &S, len: u64, objects: &[String]) -> Result<Report> {
    let parsed_refs: Vec<(&str, ObjectId)> = objects
        .iter()
        .map(|reference| Ok((reference.as_str(), parse_object_ref(reference)?)))
        .collect::<Result<Vec<_>>>()?;

    let cached = RangeCacheSource::new(source);
    match SourcePdf::open_strict_verify(&cached, len) {
        Ok(pdf) => {
            if is_encrypted_trailer(&pdf.document.trailer) {
                return Err(encrypted_error());
            }
            let tree = PageTreeResolver::validated(&pdf.document)?;
            let pages = tree.validated_pages().ok_or("Missing page tree")?;
            if pages.is_empty() {
                return Err(no_pages_error());
            }
            check_page_count_ceiling(pages.len())?;
            let mut warnings = Vec::new();
            if len <= MAX_EAGER_BYTES {
                check_streams(&pdf.document, pages, &mut warnings, |id, stream, limit| {
                    pdf.with_bytes(id, stream, limit)
                })?;
            }
            for &(reference, id) in &parsed_refs {
                inspect_indexed(&pdf.document, reference, id)?;
            }
            Ok(Report {
                page_count: u32::try_from(pages.len())?,
                warnings,
                pages_missing: false,
            })
        }
        Err(error) => {
            if error.downcast_ref::<NativeError>().is_some_and(|e| {
                matches!(
                    e.code,
                    NativeErrorCode::Encrypted | NativeErrorCode::NeedsPassword
                )
            }) || SourcePdf::trailer_encrypt_entry(&cached, len)
                .ok()
                .flatten()
                .is_some()
            {
                return Err(encrypted_error());
            }
            if is_terminal_native_error(error.as_ref()) || len > MAX_EAGER_BYTES {
                return Err(error);
            }
            let bytes = read_eager(source, len)?;
            let mut warnings = Vec::new();
            let (doc, pages) = load(&bytes, &mut warnings)?;
            check(&doc, &pages, &mut warnings)?;
            for &(reference, id) in &parsed_refs {
                inspect(&doc, reference, id)?;
            }
            Ok(Report {
                page_count: u32::try_from(pages.len())?,
                warnings,
                pages_missing: false,
            })
        }
    }
}

pub(super) enum AssembleInput<'a, S: ByteSource> {
    Indexed {
        pdf: SourcePdf<RangeCacheSource<&'a S>>,
        pages: Vec<ObjectId>,
    },
    Eager {
        doc: Document,
        pages: Vec<ObjectId>,
        reals: Reals,
    },
}

impl<S: ByteSource> AssembleInput<'_, S> {
    pub(super) fn document(&self) -> &Document {
        match self {
            Self::Indexed { pdf, .. } => &pdf.document,
            Self::Eager { doc, .. } => doc,
        }
    }

    pub(super) fn pages(&self) -> &[ObjectId] {
        match self {
            Self::Indexed { pages, .. } | Self::Eager { pages, .. } => pages,
        }
    }

    pub(super) fn reals(&self) -> &Reals {
        match self {
            Self::Indexed { pdf, .. } => pdf.reals(),
            Self::Eager { reals, .. } => reals,
        }
    }

    pub(super) fn stream_range(&self, id: ObjectId) -> Option<(u64, u64)> {
        match self {
            Self::Indexed { pdf, .. } => pdf.stream_range(id).map(|(_, offset, len)| (offset, len)),
            Self::Eager { .. } => None,
        }
    }

    pub(super) fn read_page_content(&self, page_id: ObjectId) -> Result<Vec<u8>> {
        match self {
            Self::Indexed { pdf, .. } => Ok(page_content_read_with_limit(
                &pdf.document,
                page_id,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
                |id, stream, limit| pdf.with_bytes(id, stream, limit),
            )?),
            Self::Eager { doc, .. } => Ok(page_content_with_limit(
                doc,
                page_id,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            )?),
        }
    }
}

fn open_assemble_input<'a, S: ByteSource>(
    source: &'a S,
    len: u64,
    warnings: &mut Vec<String>,
) -> Result<AssembleInput<'a, S>> {
    let cached = RangeCacheSource::new(source);
    match SourcePdf::open_plaintext(cached, len) {
        Ok(pdf) => {
            if is_encrypted_trailer(&pdf.document.trailer) {
                return Err(encrypted_error());
            }
            let tree = PageTreeResolver::validated(&pdf.document)?;
            let pages = tree.validated_pages().ok_or("Missing page tree")?;
            if pages.is_empty() {
                return Err(no_pages_error());
            }
            check_page_count_ceiling(pages.len())?;
            let pages = pages.to_vec();
            Ok(AssembleInput::Indexed { pdf, pages })
        }
        Err(error) => {
            if error.downcast_ref::<NativeError>().is_some_and(|e| {
                matches!(
                    e.code,
                    NativeErrorCode::Encrypted | NativeErrorCode::NeedsPassword
                )
            }) || SourcePdf::trailer_encrypt_entry(&RangeCacheSource::new(source), len)
                .ok()
                .flatten()
                .is_some()
            {
                return Err(encrypted_error());
            }
            if is_terminal_native_error(error.as_ref()) || len > MAX_EAGER_BYTES {
                return Err(error);
            }
            let bytes = read_eager(source, len)?;
            let (doc, pages) = load(&bytes, warnings)?;
            assert_plaintext_base(&doc, "Cannot assemble encrypted PDFs")?;
            let reals = write::spellings(&bytes, &doc)?;
            Ok(AssembleInput::Eager { doc, pages, reals })
        }
    }
}

fn assemble_sources<S: ByteSource>(
    inputs: &[(S, u64)],
    primary: Option<usize>,
    selections: &[Selection],
    coalesce: bool,
    output: &mut impl Write,
) -> Result<Report> {
    if selections.is_empty()
        || primary.is_some_and(|p| p >= inputs.len())
        || selections.iter().any(|s| s.input >= inputs.len())
    {
        return Err("Invalid page selection or primary input".into());
    }
    #[cfg(target_family = "wasm")]
    for (_, len) in inputs {
        ensure_eager_len(*len)?;
    }

    let mut warnings = Vec::new();
    let mut loaded = Vec::with_capacity(inputs.len());
    for (source, len) in inputs {
        loaded.push(open_assemble_input(source, *len, &mut warnings)?);
    }
    let mut reals = Reals::new();
    let mut stream_origins = pages::StreamOrigins::new();
    let (mut doc, pages) = pages::assemble(
        &loaded,
        primary,
        selections,
        coalesce,
        &mut reals,
        &mut stream_origins,
    )?;
    let page_count = u32::try_from(pages.len())?;
    assert_plaintext_base(&doc, "Cannot assemble encrypted PDFs")?;
    doc.prune_objects();
    // A full save regenerates these containers. Their old numbers and
    // those of pruned objects must not inflate the new trailer /Size.
    doc.objects
        .retain(|_, obj| !matches!(obj.type_name(), Ok(b"XRef" | b"ObjStm" | b"Linearized")));
    doc.max_id = doc.objects.keys().next_back().ok_or("Empty PDF")?.0;
    if doc.max_id == u32::MAX {
        return Err("PDF object id overflow".into());
    }
    write::save_with_streams(
        &doc,
        &reals,
        |id| {
            let &(input_index, offset, len) = stream_origins.get(&id)?;
            Some((&inputs[input_index].0, offset, len))
        },
        output,
    )?;
    Ok(Report {
        page_count,
        warnings,
        pages_missing: false,
    })
}

/// Shared indexed modern writer used by `LosslessRewrite`, `OptimizeRewrite`,
/// and desktop file-backed optimization without materializing whole-file copies.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn write_modern_document<S: ByteSource>(
    doc: &mut Document,
    reals: &Reals,
    source: &S,
    raw: impl Fn(ObjectId) -> Option<(u64, u64)>,
    recompress_streams: bool,
    output: &mut impl Write,
) -> Result<u32> {
    let tree = PageTreeResolver::validated(doc)?;
    let pages = tree.validated_pages().ok_or("Missing page tree")?;
    if pages.is_empty() {
        return Err(no_pages_error());
    }
    check_page_count_ceiling(pages.len())?;
    let page_count = u32::try_from(pages.len())?;
    assert_plaintext_base(doc, "Cannot rewrite an encrypted PDF")?;
    doc.prune_objects();
    // A full save regenerates these containers. Their old numbers and
    // those of pruned objects must not inflate the new trailer /Size.
    doc.objects
        .retain(|_, obj| !matches!(obj.type_name(), Ok(b"XRef" | b"ObjStm" | b"Linearized")));
    doc.max_id = doc.objects.keys().next_back().ok_or("Empty PDF")?.0;
    if doc.max_id == u32::MAX {
        return Err("PDF object id overflow".into());
    }
    // Enforce the per-stream admission ceiling before writing any output bytes.
    for (&id, obj) in &doc.objects {
        if let Object::Stream(stream) = obj {
            let raw_len = raw(id).map_or(stream.content.len() as u64, |(_, stream_len)| stream_len);
            if raw_len > MAX_EAGER_BYTES {
                return Err(too_large_stream(raw_len));
            }
        }
    }
    write::save_modern_indexed(doc, reals, None, source, raw, recompress_streams, output)?;
    Ok(page_count)
}

fn execute_classic_indexed<S: ByteSource>(
    operation: &Operation,
    inputs: &[(S, u64)],
    output: &mut impl Write,
) -> Result<Report> {
    if inputs.len() != 1 {
        return Err("Expected one PDF input".into());
    }
    let (source, len) = &inputs[0];
    #[cfg(target_family = "wasm")]
    ensure_eager_len(*len)?;

    let cached = RangeCacheSource::new(source);
    match SourcePdf::open_plaintext(cached, *len) {
        Ok(mut pdf) => {
            if is_encrypted_trailer(&pdf.document.trailer) {
                return Err(encrypted_error());
            }
            let tree = PageTreeResolver::validated(&pdf.document)?;
            let pages = tree.validated_pages().ok_or("Missing page tree")?;
            if pages.is_empty() {
                return Err(no_pages_error());
            }
            check_page_count_ceiling(pages.len())?;
            let pages = pages.to_vec();
            let page_count = u32::try_from(pages.len())?;
            assert_plaintext_base(&pdf.document, "Cannot rewrite an encrypted PDF")?;
            if let Operation::Rotate { rotations } = operation {
                pages::rotate(&mut pdf.document, &pages, rotations)?;
            }
            pdf.document.prune_objects();
            pdf.document.objects.retain(|_, obj| {
                !matches!(obj.type_name(), Ok(b"XRef" | b"ObjStm" | b"Linearized"))
            });
            pdf.document.max_id = pdf
                .document
                .objects
                .keys()
                .next_back()
                .ok_or("Empty PDF")?
                .0;
            if pdf.document.max_id == u32::MAX {
                return Err("PDF object id overflow".into());
            }
            // Enforce the per-stream admission ceiling before writing any output bytes.
            for (&id, obj) in &pdf.document.objects {
                if let Object::Stream(stream) = obj {
                    let raw_len = pdf
                        .stream_range(id)
                        .map_or(stream.content.len() as u64, |(_, _, stream_len)| stream_len);
                    if raw_len > MAX_EAGER_BYTES {
                        return Err(too_large_stream(raw_len));
                    }
                }
            }
            write::save_with_streams(
                &pdf.document,
                pdf.reals(),
                |id| {
                    pdf.stream_range(id)
                        .map(|(_, offset, stream_len)| (source, offset, stream_len))
                },
                output,
            )?;
            Ok(Report {
                page_count,
                warnings: Vec::new(),
                pages_missing: false,
            })
        }
        Err(error) => {
            if error.downcast_ref::<NativeError>().is_some_and(|e| {
                matches!(
                    e.code,
                    NativeErrorCode::Encrypted | NativeErrorCode::NeedsPassword
                )
            }) || SourcePdf::trailer_encrypt_entry(&RangeCacheSource::new(source), *len)
                .ok()
                .flatten()
                .is_some()
            {
                return Err(encrypted_error());
            }
            if is_terminal_native_error(error.as_ref()) || *len > MAX_EAGER_BYTES {
                return Err(error);
            }
            execute_mutating(operation, inputs, output)
        }
    }
}

fn execute_rewrite_modern<S: ByteSource>(
    operation: &Operation,
    inputs: &[(S, u64)],
    output: &mut impl Write,
) -> Result<Report> {
    if inputs.len() != 1 {
        return Err("Expected one PDF input".into());
    }
    let (source, len) = &inputs[0];
    #[cfg(target_family = "wasm")]
    ensure_eager_len(*len)?;

    let recompress_streams = matches!(operation, Operation::OptimizeRewrite { recompress: true });
    let cached = RangeCacheSource::new(source);
    let opened = if matches!(operation, Operation::LosslessRewrite) {
        open_modern_indexed(&cached, *len)
    } else {
        SourcePdf::open_plaintext(&cached, *len).map(|pdf| (pdf, None))
    };
    match opened {
        Ok((mut pdf, trailer_reals)) => {
            if is_encrypted_trailer(&pdf.document.trailer) {
                return Err(encrypted_error());
            }
            let tree = PageTreeResolver::validated(&pdf.document)?;
            let pages = tree.validated_pages().ok_or("Missing page tree")?;
            if pages.is_empty() {
                return Err(no_pages_error());
            }
            check_page_count_ceiling(pages.len())?;
            let page_count = u32::try_from(pages.len())?;
            assert_plaintext_base(&pdf.document, "Cannot rewrite an encrypted PDF")?;
            pdf.document.prune_objects();
            // A full save regenerates these containers. Their old numbers and
            // those of pruned objects must not inflate the new trailer /Size.
            pdf.document.objects.retain(|_, obj| {
                !matches!(obj.type_name(), Ok(b"XRef" | b"ObjStm" | b"Linearized"))
            });
            pdf.document.max_id = pdf
                .document
                .objects
                .keys()
                .next_back()
                .ok_or("Empty PDF")?
                .0;
            if pdf.document.max_id == u32::MAX {
                return Err("PDF object id overflow".into());
            }
            // Enforce the per-stream admission ceiling before writing any output bytes.
            for (&id, obj) in &pdf.document.objects {
                if let Object::Stream(stream) = obj {
                    let raw_len = pdf
                        .stream_range(id)
                        .map_or(stream.content.len() as u64, |(_, _, stream_len)| stream_len);
                    if raw_len > MAX_EAGER_BYTES {
                        return Err(too_large_stream(raw_len));
                    }
                }
            }
            write::save_modern_indexed(
                &pdf.document,
                pdf.reals(),
                trailer_reals.as_ref(),
                source,
                |id| {
                    pdf.stream_range(id)
                        .map(|(_, offset, stream_len)| (offset, stream_len))
                },
                recompress_streams,
                output,
            )?;
            Ok(Report {
                page_count,
                warnings: Vec::new(),
                pages_missing: false,
            })
        }
        Err(error) => {
            if error.downcast_ref::<NativeError>().is_some_and(|e| {
                matches!(
                    e.code,
                    NativeErrorCode::Encrypted | NativeErrorCode::NeedsPassword
                )
            }) || SourcePdf::trailer_encrypt_entry(&RangeCacheSource::new(source), *len)
                .ok()
                .flatten()
                .is_some()
            {
                return Err(encrypted_error());
            }
            if is_terminal_native_error(error.as_ref()) || *len > MAX_EAGER_BYTES {
                return Err(error);
            }
            execute_mutating(operation, inputs, output)
        }
    }
}

const MAX_TRAILER_WINDOW_BYTES: u64 = 4 * 1024 * 1024;
const MAX_VERIFY_DEPTH: usize = 256;
const STREAM_COMPARE_CHUNK_BYTES: usize = 64 * 1024;

fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

fn is_pdf_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn skip_pdf_ws_and_comments(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() {
        if is_pdf_whitespace(bytes[pos]) {
            pos += 1;
        } else if bytes[pos] == b'%' {
            while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
        } else {
            break;
        }
    }
    pos
}

/// Given `bytes[start..]` beginning with `<<`, returns the exclusive end offset
/// immediately after its matching `>>`, honoring PDF literal strings, hex
/// strings, comments, and nested dictionaries.
fn scan_pdf_dict_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start..start + 2) != Some(b"<<") {
        return None;
    }
    let mut i = start;
    let mut dict_depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                i += 1;
                let mut parens = 1usize;
                while i < bytes.len() && parens > 0 {
                    match bytes[i] {
                        b'\\' => i = i.saturating_add(2),
                        b'(' => {
                            parens += 1;
                            i += 1;
                        }
                        b')' => {
                            parens -= 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                if parens != 0 {
                    return None;
                }
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'<') {
                    dict_depth += 1;
                    i += 2;
                } else {
                    i += 1;
                    while i < bytes.len() && bytes[i] != b'>' {
                        i += 1;
                    }
                    if i >= bytes.len() {
                        return None;
                    }
                    i += 1;
                }
            }
            b'>' => {
                if bytes.get(i + 1) == Some(&b'>') {
                    if dict_depth == 0 {
                        return None;
                    }
                    dict_depth -= 1;
                    i += 2;
                    if dict_depth == 0 {
                        return Some(i);
                    }
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn find_terminal_startxref(tail: &[u8], expected_xref_start: u64) -> Option<usize> {
    let needle = b"startxref";
    let expected_str = expected_xref_start.to_string();
    for pos in (0..=tail.len().checked_sub(needle.len())?).rev() {
        if &tail[pos..pos + needle.len()] != needle {
            continue;
        }
        if pos > 0 && !is_pdf_whitespace(tail[pos - 1]) && !is_pdf_delimiter(tail[pos - 1]) {
            continue;
        }
        let after_kw = pos + needle.len();
        if !tail
            .get(after_kw)
            .is_some_and(|&b| is_pdf_whitespace(b) || b == b'%')
        {
            continue;
        }
        let num_start = skip_pdf_ws_and_comments(tail, after_kw);
        let mut num_end = num_start;
        while tail.get(num_end).is_some_and(u8::is_ascii_digit) {
            num_end += 1;
        }
        if num_end == num_start || &tail[num_start..num_end] != expected_str.as_bytes() {
            continue;
        }
        let mut eof_pos = num_end;
        loop {
            while tail.get(eof_pos).is_some_and(|&b| is_pdf_whitespace(b)) {
                eof_pos += 1;
            }
            if tail.get(eof_pos..eof_pos + 5) == Some(b"%%EOF")
                && tail[eof_pos + 5..].iter().copied().all(is_pdf_whitespace)
            {
                return Some(pos);
            }
            if tail.get(eof_pos) == Some(&b'%') {
                while eof_pos < tail.len() && tail[eof_pos] != b'\n' && tail[eof_pos] != b'\r' {
                    eof_pos += 1;
                }
            } else {
                break;
            }
        }
    }
    None
}

fn extract_raw_terminal_trailer_dict_bytes<S: ByteSource>(
    source: &S,
    len: u64,
    xref_start: u64,
) -> Result<(Vec<u8>, bool)> {
    if xref_start >= len {
        return Err("Invalid cross-reference offset".into());
    }
    let head_len = (len - xref_start).min(MAX_TRAILER_WINDOW_BYTES) as usize;
    let mut head = vec![0u8; head_len];
    source
        .read_at(xref_start, &mut head)
        .map_err(io_domain_error)?;
    let pos = skip_pdf_ws_and_comments(&head, 0);

    // Classic xref table: `xref ... trailer << ... >> startxref <xref_start> %%EOF`
    if head.get(pos..pos + 4) == Some(b"xref")
        && head
            .get(pos + 4)
            .is_some_and(|&b| is_pdf_whitespace(b) || b == b'%')
    {
        let tail_start = xref_start.max(len.saturating_sub(MAX_TRAILER_WINDOW_BYTES));
        let tail_owned;
        let tail = if tail_start == xref_start {
            head.as_slice()
        } else {
            let tail_len = (len - tail_start) as usize;
            let mut buf = vec![0u8; tail_len];
            source
                .read_at(tail_start, &mut buf)
                .map_err(io_domain_error)?;
            tail_owned = buf;
            tail_owned.as_slice()
        };
        let startxref_pos = find_terminal_startxref(tail, xref_start)
            .ok_or("Unable to locate terminal startxref marker")?;
        let needle = b"trailer";
        let mut cursor = 0usize;
        while cursor + needle.len() <= startxref_pos {
            let Some(rel) = tail[cursor..startxref_pos]
                .windows(needle.len())
                .position(|w| w == needle)
            else {
                break;
            };
            let kw = cursor + rel;
            cursor = kw + 1;
            let before_ok = kw == 0 || is_pdf_whitespace(tail[kw - 1]);
            let after_kw = kw + needle.len();
            let after_ok = tail
                .get(after_kw)
                .is_some_and(|&b| is_pdf_whitespace(b) || b == b'<' || b == b'%');
            if !before_ok || !after_ok {
                continue;
            }
            let dict_start = skip_pdf_ws_and_comments(tail, after_kw);
            let Some(dict_end) = scan_pdf_dict_end(tail, dict_start) else {
                continue;
            };
            if skip_pdf_ws_and_comments(tail, dict_end) == startxref_pos {
                return Ok((tail[dict_start..dict_end].to_vec(), false));
            }
        }
        return Err("Unable to isolate classic PDF trailer dictionary".into());
    }

    // XRef stream: `<num> <gen> obj << ... >> stream`
    let mut p = pos;
    let num_start = p;
    while head.get(p).is_some_and(u8::is_ascii_digit) {
        p += 1;
    }
    if p == num_start {
        return Err("Unrecognized terminal cross-reference header".into());
    }
    let after_num = skip_pdf_ws_and_comments(&head, p);
    if after_num == p {
        return Err("Malformed cross-reference stream object header".into());
    }
    p = after_num;
    let gen_start = p;
    while head.get(p).is_some_and(u8::is_ascii_digit) {
        p += 1;
    }
    if p == gen_start {
        return Err("Malformed cross-reference stream generation".into());
    }
    let after_gen = skip_pdf_ws_and_comments(&head, p);
    if after_gen == p || head.get(after_gen..after_gen + 3) != Some(b"obj") {
        return Err("Expected obj keyword in cross-reference stream".into());
    }
    let after_obj = after_gen + 3;
    if !head
        .get(after_obj)
        .is_some_and(|&b| is_pdf_whitespace(b) || is_pdf_delimiter(b))
    {
        return Err("Malformed cross-reference stream obj delimiter".into());
    }
    let dict_start = skip_pdf_ws_and_comments(&head, after_obj);
    let dict_end = scan_pdf_dict_end(&head, dict_start)
        .ok_or("Unable to isolate cross-reference stream dictionary")?;
    let stream_pos = skip_pdf_ws_and_comments(&head, dict_end);
    if head.get(stream_pos..stream_pos + 6) != Some(b"stream")
        || !matches!(head.get(stream_pos + 6), Some(b'\r' | b'\n'))
    {
        return Err("Cross-reference stream dictionary is not followed by stream keyword".into());
    }
    Ok((head[dict_start..dict_end].to_vec(), true))
}

fn parse_raw_trailer_dict(dict_bytes: &[u8]) -> Result<(Dictionary, Reals)> {
    let mut synthetic = Vec::with_capacity(dict_bytes.len() + 128);
    synthetic.extend_from_slice(b"%PDF-1.7\n");
    let obj_off = synthetic.len();
    synthetic.extend_from_slice(b"1 0 obj\n");
    synthetic.extend_from_slice(dict_bytes);
    synthetic.extend_from_slice(b"\nendobj\n");
    let xref_off = synthetic.len();
    synthetic.extend_from_slice(
        format!(
            "xref\n0 2\n0000000000 65535 f \n{obj_off:010} 00000 n \ntrailer\n<< /Size 2 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
        )
        .as_bytes(),
    );
    let slice = synthetic.as_slice();
    let len = slice.len() as u64;
    let reader = Reader::new(slice, len)?;
    let index = reader.index()?;
    let mut loader = TargetedLoader::new(&reader, &index);
    loader.ensure_object((1, 0))?;
    let mut pdf = SourcePdf::from_targeted_parts_pub(loader.into_parts(), slice, len);
    let dict = match pdf.document.objects.remove(&(1, 0)) {
        Some(Object::Dictionary(dict)) => dict,
        _ => return Err("Terminal PDF trailer is not a dictionary".into()),
    };
    let reals = pdf.take_reals();
    Ok((dict, reals))
}

fn read_raw_terminal_trailer<S: ByteSource>(
    source: &S,
    len: u64,
    xref_start: u64,
) -> Result<(Dictionary, Reals)> {
    let (dict_bytes, is_stream) = extract_raw_terminal_trailer_dict_bytes(source, len, xref_start)?;
    let (trailer, reals) = parse_raw_trailer_dict(&dict_bytes)?;
    // A classic trailer may use a private key that the new xref stream must own.
    // Dropping that key on both sides of the comparison would hide its loss.
    if !is_stream
        && trailer.iter().any(|(key, _)| {
            write::is_mechanical_trailer_key(key)
                && !matches!(key.as_slice(), b"Size" | b"Prev" | b"XRefStm" | b"Encrypt")
        })
    {
        return Err("Classic trailer key conflicts with cross-reference stream metadata".into());
    }
    Ok((trailer, reals))
}

fn non_mechanical_trailer(raw: &Dictionary) -> Dictionary {
    let mut kept = Dictionary::new();
    for (key, value) in raw.iter() {
        if !write::is_mechanical_trailer_key(key) {
            kept.set(key.clone(), value.clone());
        }
    }
    kept
}

/// Opens a plaintext PDF via the indexed reader while also preserving any
/// non-mechanical keys present in the raw terminal trailer dictionary.
fn open_modern_indexed<'a, S: ByteSource>(
    cached: &'a RangeCacheSource<&'a S>,
    len: u64,
) -> Result<(SourcePdf<&'a RangeCacheSource<&'a S>>, Option<Reals>)> {
    let pdf = SourcePdf::open_plaintext(cached, len)?;
    let xref_start = pdf.xref_start_offset();
    let Ok((raw_trailer, trailer_reals)) = read_raw_terminal_trailer(cached, len, xref_start)
    else {
        return Ok((pdf, None));
    };
    let has_extra = raw_trailer
        .iter()
        .any(|(key, _)| !write::is_mechanical_trailer_key(key) && !pdf.document.trailer.has(key));
    if !has_extra {
        return Ok((pdf, Some(trailer_reals)));
    }
    drop(pdf);
    let (reader, index) = open_append_base_index(cached, len)?;
    let mut target = TargetedLoader::new(&reader, &index);
    for (key, value) in raw_trailer.iter() {
        if !write::is_mechanical_trailer_key(key) && !target.document.trailer.has(key) {
            target.document.trailer.set(key.clone(), value.clone());
        }
    }
    target.load_remaining_reachable(&[])?;
    let rebuilt = SourcePdf::from_targeted_parts_pub(target.into_parts(), cached, len);
    Ok((rebuilt, Some(trailer_reals)))
}

struct StrictSingleSectionPdf<'a, S: ByteSource> {
    pdf: SourcePdf<&'a RangeCacheSource<&'a S>>,
    pages: Vec<ObjectId>,
    raw_trailer: Dictionary,
    trailer_reals: Reals,
}

/// Opens a PDF strictly without any repair or recovery fallback, requiring:
/// - strict syntax and structure verification (base == 0, valid page tree),
/// - plaintext (no `/Encrypt`),
/// - a single cross-reference section (no `/Prev` incremental history or `/XRefStm`),
/// - zero stream/content check warnings,
/// - all objects reachable from every non-mechanical trailer key loaded with
///   preserved real-number spellings, and no reachable container objects
///   (`/XRef`, `/ObjStm`, `/Linearized`).
fn open_strict_single_section<'a, S: ByteSource>(
    cached: &'a RangeCacheSource<&'a S>,
    len: u64,
) -> Result<StrictSingleSectionPdf<'a, S>> {
    // Above the stream check ceiling we cannot establish a warning-free input.
    ensure_eager_len(len)?;
    let verified = SourcePdf::open_strict_verify(cached, len)?;
    if is_encrypted_trailer(&verified.document.trailer) {
        return Err(encrypted_error());
    }
    if verified.xref_budget().sections != 1 {
        return Err("PDF has multiple cross-reference sections or incremental history".into());
    }
    let tree = PageTreeResolver::validated(&verified.document)?;
    let pages = tree.validated_pages().ok_or("Missing page tree")?;
    if pages.is_empty() {
        return Err(no_pages_error());
    }
    check_page_count_ceiling(pages.len())?;
    let pages = pages.to_vec();
    {
        let mut warnings = Vec::new();
        check_streams(
            &verified.document,
            &pages,
            &mut warnings,
            |id, stream, limit| verified.with_bytes(id, stream, limit),
        )?;
        if !warnings.is_empty() {
            return Err(format!(
                "Strict rewrite refused due to PDF check warnings: {}",
                warnings.join("; ")
            )
            .into());
        }
    }
    let xref_start = verified.xref_start_offset();
    drop(verified);

    let (raw_trailer, trailer_reals) = read_raw_terminal_trailer(cached, len, xref_start)?;
    if is_encrypted_trailer(&raw_trailer) {
        return Err(encrypted_error());
    }
    if raw_trailer.has(b"Prev") || raw_trailer.has(b"XRefStm") {
        return Err("PDF trailer carries incremental or hybrid cross-reference history".into());
    }
    let preserved_trailer = non_mechanical_trailer(&raw_trailer);
    if !preserved_trailer.has(b"Root") {
        return Err("Terminal PDF trailer is missing /Root".into());
    }

    let (reader, index) = open_append_base_index(cached, len)?;
    let mut target = TargetedLoader::new(&reader, &index);
    target.document.trailer = preserved_trailer;
    // The loader may represent a missing reference as null. Require an actual
    // xref entry before accepting that value on both sides of a rewrite.
    let mut references = Vec::new();
    crate::pdf_source::collect_references(&target.document.trailer, &mut references);
    if references
        .iter()
        .any(|&id| !crate::pdf_source::index_has_object(&index, id))
    {
        return Err("Unresolved PDF trailer reference".into());
    }
    target.load_remaining_reachable(&[])?;
    for object in target.document.objects.values() {
        references.clear();
        crate::pdf_source::collect_object_references(object, &mut references);
        if references
            .iter()
            .any(|&id| !crate::pdf_source::index_has_object(&index, id))
        {
            return Err("Unresolved PDF object reference".into());
        }
    }
    let pdf = SourcePdf::from_targeted_parts_pub(target.into_parts(), cached, len);
    if pdf.xref_budget().sections != 1 {
        return Err("PDF has multiple cross-reference sections".into());
    }
    assert_plaintext_base(&pdf.document, "Cannot rewrite an encrypted PDF")?;
    for obj in pdf.document.objects.values() {
        if matches!(obj.type_name(), Ok(b"XRef" | b"ObjStm" | b"Linearized")) {
            return Err(
                "Strict rewrite refused: reachable object has container or linearization type"
                    .into(),
            );
        }
    }
    let checked_tree = PageTreeResolver::validated(&pdf.document)?;
    let checked_pages = checked_tree.validated_pages().ok_or("Missing page tree")?;
    if checked_pages != pages.as_slice() {
        return Err("Strict rewrite refused: page tree mismatch".into());
    }

    Ok(StrictSingleSectionPdf {
        pdf,
        pages,
        raw_trailer,
        trailer_reals,
    })
}

fn execute_strict_lossless_rewrite<S: ByteSource>(
    inputs: &[(S, u64)],
    output: &mut impl Write,
) -> Result<Report> {
    if inputs.len() != 1 {
        return Err("Expected one PDF input".into());
    }
    let (source, len) = &inputs[0];
    #[cfg(target_family = "wasm")]
    ensure_eager_len(*len)?;

    let cached = RangeCacheSource::new(source);
    let mut strict = open_strict_single_section(&cached, *len)?;
    crate::conformance::require_plain_pdf(&strict.pdf.document, |id, stream, limit| {
        strict.pdf.with_bytes(id, stream, limit)
    })?;
    let page_count = u32::try_from(strict.pages.len())?;

    strict.pdf.document.prune_objects();
    strict.pdf.document.max_id = strict
        .pdf
        .document
        .objects
        .keys()
        .next_back()
        .ok_or("Empty PDF")?
        .0;
    if strict.pdf.document.max_id == u32::MAX {
        return Err("PDF object id overflow".into());
    }
    for (&id, obj) in &strict.pdf.document.objects {
        if let Object::Stream(stream) = obj {
            let raw_len = strict
                .pdf
                .stream_range(id)
                .map_or(stream.content.len() as u64, |(_, _, stream_len)| stream_len);
            if raw_len > MAX_EAGER_BYTES {
                return Err(too_large_stream(raw_len));
            }
        }
    }

    write::save_modern_indexed(
        &strict.pdf.document,
        strict.pdf.reals(),
        Some(&strict.trailer_reals),
        source,
        |id| {
            strict
                .pdf
                .stream_range(id)
                .map(|(_, offset, stream_len)| (offset, stream_len))
        },
        false,
        output,
    )?;

    Ok(Report {
        page_count,
        warnings: Vec::new(),
        pages_missing: false,
    })
}

enum StreamSlice<'a, S: ByteSource> {
    Source(&'a S, u64, u64),
    Loaded(&'a [u8]),
}

impl<S: ByteSource> StreamSlice<'_, S> {
    fn len(&self) -> u64 {
        match self {
            Self::Source(_, _, len) => *len,
            Self::Loaded(bytes) => bytes.len() as u64,
        }
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        match self {
            Self::Source(source, base, _) => {
                source.read_at(*base + offset, buf).map_err(io_domain_error)
            }
            Self::Loaded(bytes) => {
                let start = usize::try_from(offset)?;
                let end = start
                    .checked_add(buf.len())
                    .ok_or("Stream offset overflow")?;
                let slice = bytes
                    .get(start..end)
                    .ok_or("Unexpected EOF while comparing stream bytes")?;
                buf.copy_from_slice(slice);
                Ok(())
            }
        }
    }
}

fn stream_slice<'a, S: ByteSource>(
    pdf: &'a SourcePdf<&'a RangeCacheSource<&'a S>>,
    source: &'a S,
    id: ObjectId,
    stream: &'a Stream,
) -> StreamSlice<'a, S> {
    match pdf.stream_range(id) {
        Some((_, offset, len)) if stream.content.is_empty() => {
            StreamSlice::Source(source, offset, len)
        }
        _ => StreamSlice::Loaded(&stream.content),
    }
}

fn resolved_stream_length(doc: &Document, stream: &Stream) -> Result<u64> {
    let raw = stream.dict.get(b"Length")?;
    let resolved = match raw {
        Object::Reference(id) => doc.get_object(*id)?,
        other => other,
    };
    let len = resolved.as_i64()?;
    u64::try_from(len).map_err(|_| "Negative PDF stream /Length".into())
}

fn streams_bytes_equal<S: ByteSource>(
    a: &StreamSlice<'_, S>,
    b: &StreamSlice<'_, S>,
) -> Result<bool> {
    let total = a.len();
    if total != b.len() {
        return Ok(false);
    }
    let mut buf_a = vec![0u8; (total as usize).min(STREAM_COMPARE_CHUNK_BYTES)];
    let mut buf_b = vec![0u8; buf_a.len()];
    let mut pos = 0u64;
    while pos < total {
        let n = (total - pos).min(buf_a.len() as u64) as usize;
        a.read_exact_at(pos, &mut buf_a[..n])?;
        b.read_exact_at(pos, &mut buf_b[..n])?;
        if buf_a[..n] != buf_b[..n] {
            return Ok(false);
        }
        pos += n as u64;
    }
    Ok(true)
}

fn real_spelling_string(reals: &Reals, id: ObjectId, path: &[u8], value: f32) -> String {
    lookup_real_spelling(reals, id, path, value)
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}

#[allow(clippy::too_many_arguments)]
fn objects_semantically_equal(
    a: &Object,
    b: &Object,
    a_reals: &Reals,
    b_reals: &Reals,
    a_id: ObjectId,
    b_id: ObjectId,
    path: &mut Vec<u8>,
    refs: &mut Vec<ObjectId>,
    depth: usize,
) -> Result<bool> {
    if depth > MAX_VERIFY_DEPTH {
        return Err("PDF object nesting exceeded verification depth limit".into());
    }
    match (a, b) {
        (Object::Null, Object::Null) => Ok(true),
        (Object::Boolean(x), Object::Boolean(y)) => Ok(x == y),
        (Object::Integer(x), Object::Integer(y)) => Ok(x == y),
        (Object::Real(x), Object::Real(y)) => {
            if !x.is_finite() || !y.is_finite() || x != y {
                return Ok(false);
            }
            let sx = real_spelling_string(a_reals, a_id, path, *x);
            let sy = real_spelling_string(b_reals, b_id, path, *y);
            Ok(decimal(&sx) == decimal(&sy))
        }
        // Whole-number PDF reals (e.g. `0.0`, `612.0`) serialize as exact decimal
        // integers (`0`, `612`) through the spelling-aware writer; accept them only
        // when the exact decimal representation matches without precision loss.
        (Object::Real(x), Object::Integer(y)) => {
            if !x.is_finite() {
                return Ok(false);
            }
            let sx = real_spelling_string(a_reals, a_id, path, *x);
            let sy = y.to_string();
            Ok(decimal(&sx) == decimal(&sy))
        }
        (Object::Name(x), Object::Name(y)) => Ok(x == y),
        (Object::String(x, _), Object::String(y, _)) => Ok(x == y),
        (Object::Reference(x), Object::Reference(y)) => {
            if x != y {
                return Ok(false);
            }
            refs.push(*x);
            Ok(true)
        }
        (Object::Array(xs), Object::Array(ys)) => {
            if xs.len() != ys.len() {
                return Ok(false);
            }
            for (index, (vx, vy)) in xs.iter().zip(ys.iter()).enumerate() {
                let mark = path.len();
                path_index(path, index);
                let eq = objects_semantically_equal(
                    vx,
                    vy,
                    a_reals,
                    b_reals,
                    a_id,
                    b_id,
                    path,
                    refs,
                    depth + 1,
                )?;
                path.truncate(mark);
                if !eq {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Object::Dictionary(dx), Object::Dictionary(dy)) => {
            if dx.len() != dy.len() {
                return Ok(false);
            }
            for (key, vx) in dx.iter() {
                let Ok(vy) = dy.get(key) else {
                    return Ok(false);
                };
                let mark = path.len();
                path_key(path, key);
                let eq = objects_semantically_equal(
                    vx,
                    vy,
                    a_reals,
                    b_reals,
                    a_id,
                    b_id,
                    path,
                    refs,
                    depth + 1,
                )?;
                path.truncate(mark);
                if !eq {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn execute_verify_lossless_equivalence<S: ByteSource>(inputs: &[(S, u64)]) -> Result<Report> {
    if inputs.len() != 2 {
        return Err("Expected two PDF inputs (source and candidate)".into());
    }
    let (src_source, src_len) = &inputs[0];
    let (cand_source, cand_len) = &inputs[1];
    #[cfg(target_family = "wasm")]
    {
        ensure_eager_len(*src_len)?;
        ensure_eager_len(*cand_len)?;
    }

    let src_cached = RangeCacheSource::new(src_source);
    let cand_cached = RangeCacheSource::new(cand_source);
    let src = open_strict_single_section(&src_cached, *src_len)?;
    let cand = open_strict_single_section(&cand_cached, *cand_len)?;

    if src.pages != cand.pages {
        return Err("Lossless verification failed: page trees differ".into());
    }

    let src_trailer = non_mechanical_trailer(&src.raw_trailer);
    let cand_trailer = non_mechanical_trailer(&cand.raw_trailer);
    if src_trailer.len() != cand_trailer.len() {
        return Err("Lossless verification failed: non-mechanical trailer keys differ".into());
    }

    let mut path = Vec::new();
    let mut pending = Vec::new();
    for (key, src_val) in src_trailer.iter() {
        let Ok(cand_val) = cand_trailer.get(key) else {
            return Err("Lossless verification failed: missing trailer key".into());
        };
        path.clear();
        path_key(&mut path, key);
        if !objects_semantically_equal(
            src_val,
            cand_val,
            &src.trailer_reals,
            &cand.trailer_reals,
            (1, 0),
            (1, 0),
            &mut path,
            &mut pending,
            0,
        )? {
            return Err("Lossless verification failed: trailer value mismatch".into());
        }
    }

    let mut visited = std::collections::HashSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        if visited.len() > MAX_PDF_OBJECTS {
            return Err("Lossless verification exceeded PDF object limit".into());
        }
        match (
            src.pdf.document.objects.get(&id),
            cand.pdf.document.objects.get(&id),
        ) {
            (Some(Object::Stream(sa)), Some(Object::Stream(sb))) => {
                let sa_non_len = sa
                    .dict
                    .iter()
                    .filter(|(k, _)| k.as_slice() != b"Length")
                    .count();
                let sb_non_len = sb
                    .dict
                    .iter()
                    .filter(|(k, _)| k.as_slice() != b"Length")
                    .count();
                if sa_non_len != sb_non_len {
                    return Err(format!(
                        "Lossless verification failed: stream dictionary keys differ at {} {} R",
                        id.0, id.1
                    )
                    .into());
                }
                for (key, va) in sa.dict.iter() {
                    if key.as_slice() == b"Length" {
                        continue;
                    }
                    let Ok(vb) = sb.dict.get(key) else {
                        return Err(format!(
                            "Lossless verification failed: missing stream key at {} {} R",
                            id.0, id.1
                        )
                        .into());
                    };
                    path.clear();
                    path_key(&mut path, key);
                    if !objects_semantically_equal(
                        va,
                        vb,
                        src.pdf.reals(),
                        cand.pdf.reals(),
                        id,
                        id,
                        &mut path,
                        &mut pending,
                        0,
                    )? {
                        return Err(format!(
                            "Lossless verification failed: stream dictionary value mismatch at {} {} R",
                            id.0, id.1
                        )
                        .into());
                    }
                }
                let slice_a = stream_slice(&src.pdf, src_source, id, sa);
                let slice_b = stream_slice(&cand.pdf, cand_source, id, sb);
                let declared_a = resolved_stream_length(&src.pdf.document, sa)?;
                let declared_b = resolved_stream_length(&cand.pdf.document, sb)?;
                if declared_a != slice_a.len() || declared_b != slice_b.len() {
                    return Err(format!(
                        "Lossless verification failed: stream /Length mismatch at {} {} R",
                        id.0, id.1
                    )
                    .into());
                }
                if !streams_bytes_equal(&slice_a, &slice_b)? {
                    return Err(format!(
                        "Lossless verification failed: stream bytes differ at {} {} R",
                        id.0, id.1
                    )
                    .into());
                }
            }
            (Some(oa), Some(ob)) => {
                path.clear();
                if !objects_semantically_equal(
                    oa,
                    ob,
                    src.pdf.reals(),
                    cand.pdf.reals(),
                    id,
                    id,
                    &mut path,
                    &mut pending,
                    0,
                )? {
                    return Err(format!(
                        "Lossless verification failed: object {} {} R differs",
                        id.0, id.1
                    )
                    .into());
                }
            }
            _ => {
                return Err(format!(
                    "Lossless verification failed: unresolved object {} {} R",
                    id.0, id.1
                )
                .into());
            }
        }
    }

    Ok(Report {
        page_count: u32::try_from(src.pages.len())?,
        warnings: Vec::new(),
        pages_missing: false,
    })
}

fn execute_mutating<S: ByteSource>(
    operation: &Operation,
    inputs: &[(S, u64)],
    output: &mut impl Write,
) -> Result<Report> {
    if inputs.len() != 1 {
        return Err("Expected one PDF input".into());
    }
    ensure_eager_len(inputs[0].1)?;

    let bytes = read_eager(&inputs[0].0, inputs[0].1)?;
    let mut warnings = Vec::new();
    let mut pages_missing = false;
    let (mut doc, pages) = match operation {
        Operation::ConformanceRepair => load_for_repair(&bytes, &mut warnings, &mut pages_missing)?,
        _ => load(&bytes, &mut warnings)?,
    };
    let page_count = u32::try_from(pages.len())?;
    assert_plaintext_base(&doc, "Cannot rewrite an encrypted PDF")?;
    let reals = write::spellings(&bytes, &doc)?;
    if let Operation::Rotate { rotations } = operation {
        pages::rotate(&mut doc, &pages, rotations)?;
    }
    if !matches!(operation, Operation::ConformanceRepair) {
        doc.prune_objects();
    }
    // A full save regenerates these containers. Their old numbers and
    // those of pruned objects must not inflate the new trailer /Size.
    doc.objects
        .retain(|_, obj| !matches!(obj.type_name(), Ok(b"XRef" | b"ObjStm" | b"Linearized")));
    doc.max_id = doc.objects.keys().next_back().ok_or("Empty PDF")?.0;
    if doc.max_id == u32::MAX {
        return Err("PDF object id overflow".into());
    }
    if matches!(operation, Operation::OptimizeRewrite { recompress: true }) {
        let stream_ids: Vec<ObjectId> = doc
            .objects
            .iter()
            .filter_map(|(&id, obj)| matches!(obj, Object::Stream(_)).then_some(id))
            .collect();
        for id in stream_ids {
            if let Some(Object::Stream(stream)) = doc.objects.get(&id) {
                if let Some(recompressed) = recompress_loaded_stream(&doc, stream)? {
                    doc.objects.insert(id, Object::Stream(recompressed));
                }
            }
        }
    }
    write::save(
        &doc,
        &reals,
        matches!(
            operation,
            Operation::OptimizeRewrite { .. } | Operation::LosslessRewrite
        ),
        output,
    )?;
    Ok(Report {
        page_count,
        warnings,
        pages_missing,
    })
}

fn parse_object_ref(reference: &str) -> Result<ObjectId> {
    let invalid = || format!("Invalid changed PDF object reference: {reference}");
    let (number, generation) = reference
        .strip_suffix(" R")
        .and_then(|s| s.split_once(' '))
        .ok_or_else(invalid)?;
    if !number
        .bytes()
        .chain(generation.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return Err(invalid().into());
    }
    Ok((
        number.parse().map_err(|_| invalid())?,
        generation.parse().map_err(|_| invalid())?,
    ))
}

fn inspect_indexed(doc: &Document, reference: &str, id: ObjectId) -> Result<()> {
    if !matches!(doc.objects.get(&id), Some(obj) if !matches!(obj, Object::Null)) {
        return Err(format!(
            "Changed PDF object {reference} is missing from the staged output xref"
        )
        .into());
    }
    Ok(())
}

fn inspect(doc: &Document, reference: &str, id: ObjectId) -> Result<()> {
    if doc.reference_table.get(id.0).and_then(generation_of) != Some(id.1)
        || matches!(doc.get_object(id), Err(_) | Ok(Object::Null))
    {
        return Err(format!(
            "Changed PDF object {reference} is missing from the staged output xref"
        )
        .into());
    }
    Ok(())
}

fn generation_of(entry: &XrefEntry) -> Option<u16> {
    match entry {
        XrefEntry::Normal { generation, .. } => Some(*generation),
        XrefEntry::Compressed { .. } => Some(0),
        _ => None,
    }
}

// lopdf can silently skip individual objects when an entry points to the
// wrong header, even when it successfully loads the catalog and page tree.
fn missing_objects(doc: &Document) -> bool {
    doc.reference_table.entries.iter().any(|(&number, entry)| {
        generation_of(entry)
            .is_some_and(|generation| !doc.objects.contains_key(&(number, generation)))
    })
}

fn load(bytes: &[u8], warnings: &mut Vec<String>) -> Result<(Document, Vec<ObjectId>)> {
    let doc = load_document(bytes, warnings, load_pdf_bytes)?;
    let pages = page_ids(&doc)?;
    Ok((doc, pages))
}

/// `load` for the copy that an unreadable document opens as: here, and only
/// here, a damaged page tree is mended. `pages_missing`: pages of the document
/// may not be among those that are left. A file whose own index and page tree
/// agree has them all. One that was rebuilt or mended may lack some unless all
/// of it is accounted for.
fn load_for_repair(
    bytes: &[u8],
    warnings: &mut Vec<String>,
    pages_missing: &mut bool,
) -> Result<(Document, Vec<ObjectId>)> {
    let mut found = Vec::new();
    let (doc, pages) = match load(bytes, &mut found) {
        Ok(loaded) => loaded,
        Err(error) if is_page_tree_error(error.as_ref()) => {
            found.clear();
            let mut doc = load_document(bytes, &mut found, recovery::load_with_any_page_tree)?;
            *pages_missing = recovery::mend_page_tree(&mut doc)?;
            found.push("PDF page tree is damaged, kept the pages that are in the file".into());
            let pages = page_ids(&doc)?;
            (doc, pages)
        }
        Err(error) => return Err(error),
    };
    // Every step of a repair leaves a warning.
    *pages_missing |= recovery::is_cut_off(bytes)
        || (!found.is_empty() && !recovery::is_all_there(bytes, &doc, &pages));
    warnings.append(&mut found);
    Ok((doc, pages))
}

/// The code of `page_tree_damaged`, which no other refusal of a load has.
fn is_page_tree_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error
        .downcast_ref::<NativeError>()
        .is_some_and(|e| e.code == NativeErrorCode::InvalidRequest)
}

fn page_ids(doc: &Document) -> Result<Vec<ObjectId>> {
    let tree = PageTreeResolver::validated(doc)?;
    let pages = tree.validated_pages().ok_or("Missing page tree")?;
    if pages.is_empty() {
        return Err(no_pages_error());
    }
    Ok(pages.to_vec())
}

fn load_document(
    bytes: &[u8],
    warnings: &mut Vec<String>,
    parse: fn(&[u8]) -> Result<Document>,
) -> Result<Document> {
    let loaded = parse(bytes);
    let damaged = match &loaded {
        Ok(doc) => !doc.is_encrypted() && doc.xref_recovery.is_none() && missing_objects(doc),
        // A wrong offset or section start can surface as any refusal: a missing
        // page tree, a stream without an end, or too many objects.
        Err(error) => !error.downcast_ref::<NativeError>().is_some_and(|e| {
            matches!(
                e.code,
                NativeErrorCode::Encrypted | NativeErrorCode::NeedsPassword
            )
        }),
    };
    let doc = match loaded {
        Ok(doc) if !damaged => doc,
        Err(error) if !damaged => return Err(error),
        loaded => {
            // Keeps the refusal only: two parsed copies of a large file are too much.
            let first = loaded.err();
            match (parse(&recovery::without_index(bytes)), first) {
                (Ok(doc), _) => doc,
                // A rebuild that finds no document says less than the first refusal,
                // and a damaged page tree is what the repair can still mend.
                (Err(rebuild), Some(first))
                    if !rebuild.is::<NativeError>() || is_page_tree_error(first.as_ref()) =>
                {
                    return Err(first)
                }
                (Err(rebuild), _) => return Err(rebuild),
            }
        }
    };
    if doc.is_encrypted() || is_encrypted_trailer(&doc.trailer) {
        return Err(encrypted_error());
    }
    if damaged || doc.xref_recovery.is_some() {
        warnings.push("PDF file is damaged, recovered cross-reference table".into());
    }
    Ok(doc)
}

fn check(doc: &Document, pages: &[ObjectId], warnings: &mut Vec<String>) -> Result<()> {
    check_streams(doc, pages, warnings, |_, stream, _| {
        Ok(std::borrow::Cow::Borrowed(stream))
    })
}

fn validate_single_stream(
    doc: &Document,
    (number, generation): ObjectId,
    stream: &Stream,
    flate_first: bool,
    all_supported: bool,
    single_plain_flate: bool,
) -> std::result::Result<(), String> {
    if flate_first {
        inflate(&stream.content, &mut io::sink())
            .map_err(|e| format!("Cannot decode PDF stream {number} {generation} R: {e}"))?;
        if single_plain_flate {
            return Ok(());
        }
    }
    if all_supported {
        if let Err(error) = decompressed_stream_with_limit_in_document(
            doc,
            stream,
            MAX_DECOMPRESSED_PDF_STREAM_BYTES,
        ) {
            return Err(format!(
                "Cannot decode PDF stream {number} {generation} R: {error}"
            ));
        }
    }
    Ok(())
}

fn check_streams<'d>(
    doc: &'d Document,
    pages: &[ObjectId],
    warnings: &mut Vec<String>,
    read_stream: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
) -> Result<()> {
    #[cfg(not(target_family = "wasm"))]
    {
        use rayon::prelude::*;

        const CHECK_BATCH_BYTES: usize = 32 * 1024 * 1024;
        const CHECK_BATCH_ITEMS: usize = 64;

        let mut stream_batch: Vec<(ObjectId, Stream, bool, bool, bool)> = Vec::new();
        let mut batch_bytes = 0usize;
        let flush_streams = |batch: &mut Vec<(ObjectId, Stream, bool, bool, bool)>| -> Result<()> {
            if batch.is_empty() {
                return Ok(());
            }
            let results: Vec<std::result::Result<(), String>> = if batch.len() == 1 {
                batch
                    .iter()
                    .map(
                        |(id, stream, flate_first, all_supported, single_plain_flate)| {
                            validate_single_stream(
                                doc,
                                *id,
                                stream,
                                *flate_first,
                                *all_supported,
                                *single_plain_flate,
                            )
                        },
                    )
                    .collect()
            } else {
                batch
                    .par_iter()
                    .map(
                        |(id, stream, flate_first, all_supported, single_plain_flate)| {
                            validate_single_stream(
                                doc,
                                *id,
                                stream,
                                *flate_first,
                                *all_supported,
                                *single_plain_flate,
                            )
                        },
                    )
                    .collect()
            };
            batch.clear();
            for res in results {
                if let Err(message) = res {
                    return Err(message.into());
                }
            }
            Ok(())
        };

        for (&id @ (number, generation), obj) in &doc.objects {
            let Object::Stream(stream) = obj else {
                continue;
            };
            let filters = match stream.dict.get_deref(b"Filter", doc) {
                Ok(Object::Name(name)) => vec![name.as_slice()],
                Ok(Object::Array(names)) => names
                    .iter()
                    .map(|f| doc.dereference(f)?.1.as_name())
                    .collect::<lopdf::Result<Vec<_>>>()?,
                _ => continue,
            };
            let flate_first = filters.first() == Some(&b"FlateDecode".as_slice());
            let all_supported = filters.iter().all(|f| {
                matches!(
                    *f,
                    b"FlateDecode"
                        | b"LZWDecode"
                        | b"ASCII85Decode"
                        | b"ASCIIHexDecode"
                        | b"RunLengthDecode"
                )
            });
            if !flate_first && !all_supported {
                continue;
            }
            let stream = read_stream(id, stream, MAX_ENCODED_PDF_BYTES)
                .map_err(|e| format!("Cannot decode PDF stream {number} {generation} R: {e}"))?
                .into_owned();
            let single_plain_flate = filters.len() == 1 && !stream.dict.has(b"DecodeParms");
            batch_bytes = batch_bytes.saturating_add(stream.content.len());
            stream_batch.push((id, stream, flate_first, all_supported, single_plain_flate));
            if stream_batch.len() >= CHECK_BATCH_ITEMS || batch_bytes >= CHECK_BATCH_BYTES {
                flush_streams(&mut stream_batch)?;
                batch_bytes = 0;
            }
        }
        flush_streams(&mut stream_batch)?;

        let mut page_batch: Vec<(usize, Vec<u8>)> = Vec::new();
        let mut page_bytes = 0usize;
        let flush_pages =
            |batch: &mut Vec<(usize, Vec<u8>)>, warnings: &mut Vec<String>| -> Result<()> {
                if batch.is_empty() {
                    return Ok(());
                }
                let results: Vec<(usize, std::result::Result<bool, String>)> = if batch.len() == 1 {
                    batch
                        .iter()
                        .map(|(index, content)| {
                            (
                                *index,
                                parse_complete_content_with_inline_images(content)
                                    .map(|(parsed, _)| parsed.is_err())
                                    .map_err(|e| e.to_string()),
                            )
                        })
                        .collect()
                } else {
                    batch
                        .par_iter()
                        .map(|(index, content)| {
                            (
                                *index,
                                parse_complete_content_with_inline_images(content)
                                    .map(|(parsed, _)| parsed.is_err())
                                    .map_err(|e| e.to_string()),
                            )
                        })
                        .collect()
                };
                batch.clear();
                for (index, outcome) in results {
                    if outcome.map_err(Box::<dyn std::error::Error>::from)? {
                        warnings.push(format!("Invalid content on page {}", index + 1));
                    }
                }
                Ok(())
            };

        for (index, &page) in pages.iter().enumerate() {
            let content = page_content_read_with_limit(
                doc,
                page,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
                &read_stream,
            )?;
            page_bytes = page_bytes.saturating_add(content.len());
            page_batch.push((index, content));
            if page_batch.len() >= CHECK_BATCH_ITEMS || page_bytes >= CHECK_BATCH_BYTES {
                flush_pages(&mut page_batch, warnings)?;
                page_bytes = 0;
            }
        }
        flush_pages(&mut page_batch, warnings)?;
        Ok(())
    }

    #[cfg(target_family = "wasm")]
    {
        for (&id @ (number, generation), obj) in &doc.objects {
            let Object::Stream(stream) = obj else {
                continue;
            };
            let filters = match stream.dict.get_deref(b"Filter", doc) {
                Ok(Object::Name(name)) => vec![name.as_slice()],
                Ok(Object::Array(names)) => names
                    .iter()
                    .map(|f| doc.dereference(f)?.1.as_name())
                    .collect::<lopdf::Result<Vec<_>>>()?,
                _ => continue,
            };
            let flate_first = filters.first() == Some(&b"FlateDecode".as_slice());
            let all_supported = filters.iter().all(|f| {
                matches!(
                    *f,
                    b"FlateDecode"
                        | b"LZWDecode"
                        | b"ASCII85Decode"
                        | b"ASCIIHexDecode"
                        | b"RunLengthDecode"
                )
            });
            if !flate_first && !all_supported {
                continue;
            }
            let stream = read_stream(id, stream, MAX_ENCODED_PDF_BYTES)
                .map_err(|e| format!("Cannot decode PDF stream {number} {generation} R: {e}"))?;
            let single_plain_flate = filters.len() == 1 && !stream.dict.has(b"DecodeParms");
            validate_single_stream(
                doc,
                id,
                &stream,
                flate_first,
                all_supported,
                single_plain_flate,
            )
            .map_err(Box::<dyn std::error::Error>::from)?;
        }
        for (index, &page) in pages.iter().enumerate() {
            let content = page_content_read_with_limit(
                doc,
                page,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
                &read_stream,
            )?;
            if parse_complete_content_with_inline_images(&content)?
                .0
                .is_err()
            {
                warnings.push(format!("Invalid content on page {}", index + 1));
            }
        }
        Ok(())
    }
}

fn canonical_filter_name(name: &[u8]) -> &[u8] {
    match name {
        b"A85" => b"ASCII85Decode",
        b"AHx" => b"ASCIIHexDecode",
        b"Fl" => b"FlateDecode",
        other => other,
    }
}

fn is_ascii_wrapper_filter(name: &[u8]) -> bool {
    matches!(
        canonical_filter_name(name),
        b"ASCII85Decode" | b"ASCIIHexDecode"
    )
}

fn resolve_stream_filters(doc: &Document, dict: &Dictionary) -> Option<Vec<Vec<u8>>> {
    let Ok(raw) = dict.get(b"Filter") else {
        return Some(Vec::new());
    };
    match doc.resolved(raw).ok()? {
        Object::Null => Some(Vec::new()),
        Object::Name(name) => Some(vec![name.clone()]),
        Object::Array(values) => {
            let mut names = Vec::with_capacity(values.len());
            for value in values {
                let Object::Name(name) = doc.resolved(value).ok()? else {
                    return None;
                };
                names.push(name.clone());
            }
            Some(names)
        }
        _ => None,
    }
}

fn resolve_aligned_decode_parms(
    doc: &Document,
    dict: &Dictionary,
    filter_count: usize,
) -> Option<Vec<Option<Object>>> {
    let Ok(raw) = dict.get(b"DecodeParms") else {
        return Some(vec![None; filter_count]);
    };
    match doc.resolved(raw).ok()? {
        Object::Null => Some(vec![None; filter_count]),
        Object::Dictionary(_) if filter_count == 1 => Some(vec![Some(raw.clone())]),
        Object::Array(values) if values.len() == filter_count => {
            let mut entries = Vec::with_capacity(filter_count);
            for value in values {
                match doc.resolved(value).ok()? {
                    Object::Null => entries.push(None),
                    Object::Dictionary(_) => entries.push(Some(value.clone())),
                    _ => return None,
                }
            }
            Some(entries)
        }
        _ => None,
    }
}

fn is_empty_decode_parms(doc: &Document, entry: &Option<Object>) -> bool {
    match entry {
        None => true,
        Some(obj) => {
            matches!(doc.resolved(obj), Ok(Object::Null))
                || matches!(doc.resolved(obj), Ok(Object::Dictionary(d)) if d.is_empty())
        }
    }
}

fn apply_remaining_filters(dict: &mut Dictionary, filters: &[Vec<u8>], parms: &[Option<Object>]) {
    match filters {
        [] => {
            dict.remove(b"Filter");
            dict.remove(b"DecodeParms");
        }
        [single] => {
            dict.set("Filter", Object::Name(single.clone()));
            match &parms[0] {
                Some(entry) => dict.set("DecodeParms", entry.clone()),
                None => {
                    dict.remove(b"DecodeParms");
                }
            }
        }
        many => {
            dict.set(
                "Filter",
                Object::Array(many.iter().map(|n| Object::Name(n.clone())).collect()),
            );
            if parms.iter().all(Option::is_none) {
                dict.remove(b"DecodeParms");
            } else {
                dict.set(
                    "DecodeParms",
                    Object::Array(
                        parms
                            .iter()
                            .map(|entry| entry.clone().unwrap_or(Object::Null))
                            .collect(),
                    ),
                );
            }
        }
    }
}

#[cfg(not(target_family = "wasm"))]
pub(super) enum RecompressStreamKind {
    Raw,
    Flate,
    AsciiWrapped(Vec<Vec<u8>>),
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn classify_recompress_stream(
    doc: &Document,
    dict: &Dictionary,
) -> Option<RecompressStreamKind> {
    if dict.has(b"F") {
        return None;
    }
    let filters = resolve_stream_filters(doc, dict)?;
    match filters.as_slice() {
        [] if !dict.has_type(b"Metadata") => Some(RecompressStreamKind::Raw),
        [name] if canonical_filter_name(name) == b"FlateDecode" => {
            Some(RecompressStreamKind::Flate)
        }
        _ => {
            let count = filters
                .iter()
                .take_while(|name| is_ascii_wrapper_filter(name))
                .count();
            if count == 0 || count > 4 {
                return None;
            }
            let parms = resolve_aligned_decode_parms(doc, dict, filters.len())?;
            if !parms[..count]
                .iter()
                .all(|entry| is_empty_decode_parms(doc, entry))
            {
                return None;
            }
            Some(RecompressStreamKind::AsciiWrapped(filters))
        }
    }
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn recompress_stream_bytes(
    doc: &Document,
    stream_dict: &Dictionary,
    kind: &RecompressStreamKind,
    raw: &[u8],
) -> std::result::Result<Option<Stream>, String> {
    // Nothing to compress, and an empty appearance marks a note of older versions.
    if raw.is_empty() {
        return Ok(None);
    }
    let mut dict = stream_dict.clone();
    let data = match kind {
        RecompressStreamKind::Raw => {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
            encoder.write_all(raw).map_err(|e| e.to_string())?;
            dict.set("Filter", "FlateDecode");
            // Without a filter these meant nothing.
            dict.remove(b"DecodeParms");
            encoder.finish().map_err(|e| e.to_string())?
        }
        RecompressStreamKind::Flate => {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
            if inflate(raw, &mut encoder).is_err() {
                return Ok(None);
            }
            encoder.finish().map_err(|e| e.to_string())?
        }
        RecompressStreamKind::AsciiWrapped(filters) => {
            let Some(data) =
                strip_ascii_wrappers(doc, &mut dict, filters, raw, 0, raw.len() as u64)
                    .map_err(|e| e.to_string())?
            else {
                return Ok(None);
            };
            data
        }
    };
    let mut updated = Stream::new(dict, data);
    updated.allows_compression = false;
    Ok(Some(updated))
}

fn recompress_loaded_stream(doc: &Document, stream: &Stream) -> Result<Option<Stream>> {
    recompress_source_stream(
        doc,
        stream,
        stream.content.as_slice(),
        0,
        stream.content.len() as u64,
    )
}

// Indexed files and repaired in-memory PDFs must choose the same filter chain.
// Ordinary Flate/predictor data flows directly from the source into the encoder.
fn recompress_source_stream<S: ByteSource + ?Sized>(
    doc: &Document,
    stream: &Stream,
    source: &S,
    offset: u64,
    raw_len: u64,
) -> Result<Option<Stream>> {
    // Nothing to compress, and an empty appearance marks a note of older versions.
    if raw_len == 0 || stream.dict.has(b"F") {
        return Ok(None);
    }
    let Some(filters) = resolve_stream_filters(doc, &stream.dict) else {
        return Ok(None);
    };
    let mut dict = stream.dict.clone();
    let data = match filters.as_slice() {
        [] if !dict.has_type(b"Metadata") => {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
            source.copy_range(offset, raw_len, &mut encoder)?;
            dict.set("Filter", "FlateDecode");
            dict.remove(b"DecodeParms");
            encoder.finish()?
        }
        [name] if canonical_filter_name(name) == b"FlateDecode" => {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
            // A damaged stream, or one over the limit, stays as it is.
            if inflate_from_source(source, offset, raw_len, &mut encoder).is_err() {
                return Ok(None);
            }
            encoder.finish()?
        }
        _ => {
            let Some(data) =
                strip_ascii_wrappers(doc, &mut dict, &filters, source, offset, raw_len)?
            else {
                return Ok(None);
            };
            data
        }
    };
    let mut updated = Stream::new(dict, data);
    updated.allows_compression = false;
    Ok(Some(updated))
}

// ReportLab often wraps already compressed images with ASCII85. Only
// materialize that encoded stream, within the per-stream admission limit.
fn strip_ascii_wrappers<S: ByteSource + ?Sized>(
    doc: &Document,
    dict: &mut Dictionary,
    filters: &[Vec<u8>],
    source: &S,
    offset: u64,
    raw_len: u64,
) -> Result<Option<Vec<u8>>> {
    let count = filters
        .iter()
        .take_while(|name| is_ascii_wrapper_filter(name))
        .count();
    if count == 0 || count > 4 {
        return Ok(None);
    }
    let Some(parms) = resolve_aligned_decode_parms(doc, dict, filters.len()) else {
        return Ok(None);
    };
    if !parms[..count]
        .iter()
        .all(|entry| is_empty_decode_parms(doc, entry))
    {
        return Ok(None);
    }

    let mut stripped = vec![0u8; usize::try_from(raw_len)?];
    source
        .read_at(offset, &mut stripped)
        .map_err(io_domain_error)?;
    for filter in &filters[..count] {
        let mut stage_dict = Dictionary::new();
        stage_dict.set(
            "Filter",
            Object::Name(canonical_filter_name(filter).to_vec()),
        );
        let stage = Stream::new(stage_dict, stripped);
        let Ok(decoded) = decompressed_stream_with_limit(&stage, MAX_DECOMPRESSED_PDF_STREAM_BYTES)
        else {
            return Ok(None);
        };
        stripped = decoded;
    }
    let remaining = &filters[count..];
    match remaining {
        [] => {
            if dict.has_type(b"Metadata") {
                return Ok(None);
            }
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
            encoder.write_all(&stripped)?;
            stripped = encoder.finish()?;
            dict.set("Filter", "FlateDecode");
            dict.remove(b"DecodeParms");
        }
        [name] if canonical_filter_name(name) == b"FlateDecode" => {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
            if inflate(&stripped, &mut encoder).is_err() {
                return Ok(None);
            }
            let recompressed = encoder.finish()?;
            if recompressed.len() < stripped.len() {
                stripped = recompressed;
            }
            apply_remaining_filters(dict, &[b"FlateDecode".to_vec()], &parms[count..]);
        }
        _ => apply_remaining_filters(dict, remaining, &parms[count..]),
    }
    Ok(((stripped.len() as u64) < raw_len).then_some(stripped))
}

fn inflate_from_source<S: ByteSource + ?Sized>(
    source: &S,
    offset: u64,
    raw_len: u64,
    output: &mut impl Write,
) -> Result<()> {
    if raw_len == 0 {
        return Ok(());
    }
    let mut decoder = Decompress::new(true);
    let mut in_buf = vec![0u8; raw_len.min(64 * 1024) as usize];
    let mut out_buf = [0u8; 16384];
    let mut pos = 0u64;
    let mut buffered = 0usize;
    let mut cursor = 0usize;
    loop {
        if cursor == buffered && pos < raw_len {
            let to_read = (raw_len - pos).min(in_buf.len() as u64) as usize;
            source
                .read_at(offset + pos, &mut in_buf[..to_read])
                .map_err(io_domain_error)?;
            pos += to_read as u64;
            buffered = to_read;
            cursor = 0;
        }
        let before_in = decoder.total_in();
        let before_out = decoder.total_out();
        let status = decoder.decompress(
            &in_buf[cursor..buffered],
            &mut out_buf,
            FlushDecompress::None,
        )?;
        cursor += (decoder.total_in() - before_in) as usize;
        if decoder.total_out() > MAX_DECOMPRESSED_PDF_STREAM_BYTES as u64 {
            return Err("Flate stream exceeds decompression limit".into());
        }
        let produced = (decoder.total_out() - before_out) as usize;
        output.write_all(&out_buf[..produced])?;
        if status == Status::StreamEnd {
            return Ok(());
        }
        if produced == 0 && decoder.total_in() == before_in && pos == raw_len {
            return Err("Incomplete Flate stream".into());
        }
    }
}

// lopdf's permissive decoder can return an empty or partial buffer on
// corruption. Never certify or recompress a truncated Flate payload.
fn inflate(data: &[u8], output: &mut impl Write) -> Result<()> {
    inflate_from_source(data, 0, data.len() as u64, output)
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn rotate_streams_without_eager_full_file_read() {
    // A virtual ByteSource that wraps a real PDF with a 520 MiB zero-filled
    // comment prefix so its apparent length exceeds MAX_EAGER_BYTES (512 MiB),
    // and fails immediately if any caller attempts an eager whole-file read.
    struct SparseLargePdf {
        padding: u64,
        tail: Vec<u8>,
    }

    impl ByteSource for SparseLargePdf {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            assert!(
                buffer.len() <= 4 * 1024 * 1024,
                "Rotate must stream instead of eagerly reading {} bytes",
                buffer.len()
            );
            let total = self.padding + self.tail.len() as u64;
            if offset
                .checked_add(buffer.len() as u64)
                .is_none_or(|end| end > total)
            {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            for (i, byte) in buffer.iter_mut().enumerate() {
                let pos = offset + i as u64;
                *byte = if pos < self.padding {
                    if pos < 9 {
                        b"%PDF-1.7\n"[pos as usize]
                    } else if pos == self.padding - 1 {
                        b'\n'
                    } else {
                        b'%'
                    }
                } else {
                    self.tail[(pos - self.padding) as usize]
                };
            }
            Ok(())
        }

        fn copy_range(
            &self,
            mut offset: u64,
            mut len: u64,
            output: &mut impl Write,
        ) -> io::Result<()> {
            let mut buf = vec![0u8; len.min(64 * 1024) as usize];
            while len > 0 {
                let n = len.min(buf.len() as u64) as usize;
                self.read_at(offset, &mut buf[..n])?;
                output.write_all(&buf[..n])?;
                offset += n as u64;
                len -= n as u64;
            }
            Ok(())
        }
    }

    // Build a minimal 1-page PDF whose xref offsets are shifted by `padding`.
    let padding = MAX_EAGER_BYTES + 8 * 1024 * 1024;
    let obj1 = b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n";
    let obj2 = b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n";
    let obj3 = b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n";
    let mut tail = Vec::new();
    let off1 = padding + tail.len() as u64;
    tail.extend_from_slice(obj1);
    let off2 = padding + tail.len() as u64;
    tail.extend_from_slice(obj2);
    let off3 = padding + tail.len() as u64;
    tail.extend_from_slice(obj3);
    let xref_off = padding + tail.len() as u64;
    tail.extend_from_slice(
        format!(
            "xref\n0 4\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
        )
        .as_bytes(),
    );
    let total_len = padding + tail.len() as u64;
    let source = SparseLargePdf { padding, tail };

    let mut out = Vec::new();
    let report = execute_sources(
        &Operation::Rotate {
            rotations: vec![Rotation {
                degrees: 90,
                range: "1".into(),
            }],
        },
        &[(source, total_len)],
        &mut out,
    )
    .unwrap();
    assert_eq!(report.page_count, 1);
    let doc = Document::load_mem(&out).unwrap();
    let (_, page_id) = doc.get_pages().into_iter().next().unwrap();
    let rotate = doc
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Rotate")
        .unwrap()
        .as_i64()
        .unwrap();
    assert_eq!(rotate, 90);
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn optimize_keeps_empty_streams_and_drops_unused_decode_parameters() {
    use lopdf::dictionary;

    let content = b"0 0 10 10 re f\n".repeat(20);
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let note_id = doc.new_object_id();
    let popup_id = doc.new_object_id();
    let blank_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 0.into(), 0.into()],
        },
        Vec::new(),
    ));
    let content_id = doc.add_object(Stream::new(
        dictionary! {
            "DecodeParms" => dictionary! { "Predictor" => 15, "Columns" => 4 },
        },
        content.clone(),
    ));
    doc.set_object(
        note_id,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![100.into(), 100.into(), 106.into(), 106.into()],
            "Contents" => Object::string_literal("Old note"),
            "Popup" => popup_id,
            "AP" => dictionary! { "N" => blank_id },
        },
    );
    doc.set_object(
        popup_id,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
            "Parent" => note_id,
            "Rect" => vec![100.into(), 100.into(), 106.into(), 106.into()],
        },
    );
    doc.set_object(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "Contents" => content_id,
            "Annots" => vec![note_id.into(), popup_id.into()],
        },
    );
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut sound = Vec::new();
    doc.save_to(&mut sound).unwrap();
    // A wrong startxref takes the in-memory way.
    let marker = b"startxref\n";
    let at = sound
        .windows(marker.len())
        .rposition(|window| window == marker)
        .unwrap();
    let mut damaged = sound[..at].to_vec();
    damaged.extend_from_slice(b"startxref\n7\n%%EOF");

    for (name, input) in [("sound", sound), ("damaged", damaged)] {
        let mut out = Vec::new();
        execute(
            &Operation::OptimizeRewrite { recompress: true },
            &[input.as_slice()],
            &mut out,
        )
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        let doc = Document::load_mem(&out).unwrap();
        let page_id = doc.get_pages()[&1];
        let note = doc
            .objects
            .values()
            .filter_map(|object| object.as_dict().ok())
            .find(|dict| dict.has(b"Popup"))
            .unwrap();
        let view = crate::PdfRect {
            x1: 0.0,
            y1: 0.0,
            x2: 600.0,
            y2: 800.0,
        };
        assert!(
            crate::is_free_text_note_marker(&doc, note, view, 0),
            "{name}: the note became a text box"
        );
        let stream_id = doc.get_page_contents(page_id)[0];
        let stream = doc.get_object(stream_id).unwrap().as_stream().unwrap();
        assert!(!stream.dict.has(b"DecodeParms"), "{name}");
        assert!(stream.dict.has(b"Filter"), "{name}");
        assert_eq!(stream.decompressed_content().unwrap(), content, "{name}");
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod save_as_strict_tests {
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
        assert!(!allowed("/OutputIntents []", "<<>>", ""));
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
    fn strict_and_lossless_rewrite_preserve_private_trailer_keys_reals_and_streams() {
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

        for op in [Operation::LosslessRewrite, Operation::StrictLosslessRewrite] {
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
    fn verify_lossless_equivalence_rejects_trailer_object_real_and_stream_mutations() {
        let base_stream = b"0 0 10 10 re f\n";
        let source = build_classic_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
                format!(
                    "<< /Length {} >>\nstream\n{}\nendstream",
                    base_stream.len(),
                    std::str::from_utf8(base_stream).unwrap()
                )
                .as_bytes(),
                b"<< /Ratio 0.1234567890123 >>",
            ],
            1,
            "/VendorTag (keep) /VendorObj 5 0 R ",
        );

        // Missing private trailer key -> rejected even though pages match.
        let missing_trailer_key = build_classic_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
                format!(
                    "<< /Length {} >>\nstream\n{}\nendstream",
                    base_stream.len(),
                    std::str::from_utf8(base_stream).unwrap()
                )
                .as_bytes(),
                b"<< /Ratio 0.1234567890123 >>",
            ],
            1,
            "/VendorObj 5 0 R ",
        );
        let err = execute(
            &Operation::VerifyLosslessEquivalence,
            &[source.as_slice(), missing_trailer_key.as_slice()],
            &mut io::sink(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("non-mechanical trailer keys differ"),
            "unexpected error: {err}"
        );

        // Single-byte stream change with identical byte length and page count -> rejected.
        let mutated_stream = b"0 0 10 11 re f\n";
        assert_eq!(mutated_stream.len(), base_stream.len());
        let bad_stream = build_classic_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
                format!(
                    "<< /Length {} >>\nstream\n{}\nendstream",
                    mutated_stream.len(),
                    std::str::from_utf8(mutated_stream).unwrap()
                )
                .as_bytes(),
                b"<< /Ratio 0.1234567890123 >>",
            ],
            1,
            "/VendorTag (keep) /VendorObj 5 0 R ",
        );
        let err = execute(
            &Operation::VerifyLosslessEquivalence,
            &[source.as_slice(), bad_stream.as_slice()],
            &mut io::sink(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("stream bytes differ"),
            "unexpected error: {err}"
        );

        // Truncated real spelling in reachable object -> rejected.
        let truncated_real = build_classic_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
                format!(
                    "<< /Length {} >>\nstream\n{}\nendstream",
                    base_stream.len(),
                    std::str::from_utf8(base_stream).unwrap()
                )
                .as_bytes(),
                b"<< /Ratio 0.12345679 >>",
            ],
            1,
            "/VendorTag (keep) /VendorObj 5 0 R ",
        );
        let err = execute(
            &Operation::VerifyLosslessEquivalence,
            &[source.as_slice(), truncated_real.as_slice()],
            &mut io::sink(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("object 5 0 R differs"),
            "unexpected error: {err}"
        );
    }
}
