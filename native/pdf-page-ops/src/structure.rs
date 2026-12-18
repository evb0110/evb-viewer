//! Whole-document operations over immutable inputs. Only output-producing
//! operations write to the sink. The caller owns publication of that sink.
use crate::{
    check_page_count_ceiling, domain_error, io_domain_error, load_policy::*,
    parse_complete_content_with_inline_images, ByteSource, NativeError, NativeErrorCode,
    PageTreeResolver, Reader, Result, SourcePdf, TargetedLoader,
};
use evb_pdf_reader::{pdf_source::RangeCacheSource, types::PdfObjectSource};
use flate2::{write::ZlibEncoder, Compression, Decompress, FlushDecompress, Status};
use lopdf::{xref::XrefEntry, Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use ts_rs::TS;

mod pages;
mod write;

type Reals = std::collections::HashMap<ObjectId, crate::RealSpellings>;
const MAX_EAGER_BYTES: u64 = MAX_ENCODED_PDF_BYTES as u64;

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
#[ts(rename = "StructureOperation")]
pub enum Operation {
    Check,
    PageCount,
    Rewrite,
    ConformanceRepair,
    LosslessRewrite,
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

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(rename = "StructureSelection")]
pub struct Selection {
    pub input: usize,
    pub range: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(rename = "StructureRotation")]
pub struct Rotation {
    pub degrees: u16,
    pub range: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "StructureReport")]
pub struct Report {
    pub page_count: u32,
    pub warnings: Vec<String>,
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

    pub(super) fn stream_is_empty(&self, id: ObjectId, stream: &Stream) -> bool {
        match self {
            Self::Indexed { pdf, .. } => pdf
                .stream_range(id)
                .map_or(stream.content.is_empty(), |(_, _, len)| len == 0),
            Self::Eager { .. } => stream.content.is_empty(),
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
    let (mut doc, pages) = load(&bytes, &mut warnings)?;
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
            recompress(&mut doc, id)?;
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
    let loaded = load_pdf_bytes(bytes);
    let damaged = match &loaded {
        Ok(doc) => !doc.is_encrypted() && doc.xref_recovery.is_none() && missing_objects(doc),
        Err(error) => error
            .downcast_ref::<NativeError>()
            .is_some_and(|e| e.code == NativeErrorCode::CorruptXref),
    };
    let doc = if damaged {
        // Hide only the unusable terminal pointer. The normal reader still
        // applies structural, object and stream limits, then lopdf reconstructs
        // from object headers and the newest trailer, including incremental data.
        drop(loaded);
        let mut copy = bytes.to_vec();
        let marker = copy
            .windows(9)
            .rposition(|w| w == b"startxref")
            .ok_or("Missing startxref")?;
        copy[marker] = b'%';
        // A linearized PDF also has a first-page trailer with a dummy
        // startxref of zero. It cannot serve as a previous revision.
        if copy[..marker.min(1024)]
            .windows(11)
            .any(|w| w == b"/Linearized")
        {
            if let Some(first) = copy[..marker].windows(9).position(|w| w == b"startxref") {
                if copy[first + 9..]
                    .trim_ascii_start()
                    .strip_prefix(b"0")
                    .is_some_and(|tail| tail.trim_ascii_start().starts_with(b"%%EOF"))
                {
                    copy[first] = b'%';
                }
            }
        }
        load_pdf_bytes(&copy)?
    } else {
        loaded?
    };
    if doc.is_encrypted() || is_encrypted_trailer(&doc.trailer) {
        return Err(encrypted_error());
    }
    if damaged || doc.xref_recovery.is_some() {
        if !bytes.windows(7).any(|w| w == b"trailer")
            && !doc
                .objects
                .values()
                .any(|o| o.type_name().ok() == Some(b"XRef"))
        {
            return Err("Cannot recover PDF without a trailer".into());
        }
        warnings.push("PDF file is damaged, recovered cross-reference table".into());
    }
    let tree = PageTreeResolver::validated(&doc)?;
    let pages = tree.validated_pages().ok_or("Missing page tree")?;
    if pages.is_empty() {
        return Err(no_pages_error());
    }
    Ok((doc, pages.to_vec()))
}

fn check(doc: &Document, pages: &[ObjectId], warnings: &mut Vec<String>) -> Result<()> {
    check_streams(doc, pages, warnings, |_, stream, _| {
        Ok(std::borrow::Cow::Borrowed(stream))
    })
}

fn check_streams<'d>(
    doc: &'d Document,
    pages: &[ObjectId],
    warnings: &mut Vec<String>,
    read_stream: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
) -> Result<()> {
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
        if flate_first {
            inflate(&stream.content, &mut io::sink())
                .map_err(|e| format!("Cannot decode PDF stream {number} {generation} R: {e}"))?;
            if filters.len() == 1 && !stream.dict.has(b"DecodeParms") {
                continue;
            }
        }
        if all_supported {
            if let Err(error) = decompressed_stream_with_limit_in_document(
                doc,
                &stream,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            ) {
                return Err(
                    format!("Cannot decode PDF stream {number} {generation} R: {error}").into(),
                );
            }
        }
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

fn recompress(doc: &mut Document, id: ObjectId) -> Result<()> {
    // Rewrap predicted Flate bytes and strip redundant leading ASCII wrappers
    // (such as ReportLab's [/ASCII85Decode /FlateDecode]) while keeping
    // DecodeParms aligned and leaving specialized image codecs untouched.
    let (filters, is_metadata, has_external_file, original_len) = {
        let Some(Object::Stream(stream)) = doc.objects.get(&id) else {
            return Ok(());
        };
        let Some(filters) = resolve_stream_filters(doc, &stream.dict) else {
            return Ok(());
        };
        (
            filters,
            stream.dict.has_type(b"Metadata"),
            stream.dict.has(b"F"),
            stream.content.len(),
        )
    };
    if has_external_file {
        return Ok(());
    }

    if filters.is_empty() {
        if is_metadata {
            return Ok(());
        }
        let Some(Object::Stream(stream)) = doc.objects.get_mut(&id) else {
            return Ok(());
        };
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&stream.content)?;
        stream.dict.set("Filter", "FlateDecode");
        stream.set_content(encoder.finish()?);
        return Ok(());
    }

    if filters.len() == 1 && canonical_filter_name(&filters[0]) == b"FlateDecode" {
        let Some(Object::Stream(stream)) = doc.objects.get_mut(&id) else {
            return Ok(());
        };
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
        inflate(&stream.content, &mut encoder)?;
        stream.set_content(encoder.finish()?);
        return Ok(());
    }

    let ascii_prefix = filters
        .iter()
        .take_while(|name| is_ascii_wrapper_filter(name))
        .count();
    if ascii_prefix == 0 || ascii_prefix > 4 {
        return Ok(());
    }

    let (parms, content) = {
        let Some(Object::Stream(stream)) = doc.objects.get(&id) else {
            return Ok(());
        };
        let Some(parms) = resolve_aligned_decode_parms(doc, &stream.dict, filters.len()) else {
            return Ok(());
        };
        if !parms[..ascii_prefix]
            .iter()
            .all(|entry| is_empty_decode_parms(doc, entry))
        {
            return Ok(());
        }
        (parms, stream.content.clone())
    };

    let mut stripped = content;
    for filter in &filters[..ascii_prefix] {
        let mut stage_dict = Dictionary::new();
        stage_dict.set(
            "Filter",
            Object::Name(canonical_filter_name(filter).to_vec()),
        );
        let stage = Stream::new(stage_dict, stripped);
        let Ok(decoded) = decompressed_stream_with_limit(&stage, MAX_DECOMPRESSED_PDF_STREAM_BYTES)
        else {
            return Ok(());
        };
        stripped = decoded;
    }

    let remaining_filters = &filters[ascii_prefix..];
    let remaining_parms = &parms[ascii_prefix..];

    let (new_content, new_filters, new_parms) = if remaining_filters.is_empty() {
        if is_metadata {
            return Ok(());
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&stripped)?;
        let recompressed = encoder.finish()?;
        if recompressed.len() >= original_len {
            return Ok(());
        }
        (recompressed, vec![b"FlateDecode".to_vec()], vec![None])
    } else if remaining_filters.len() == 1
        && canonical_filter_name(&remaining_filters[0]) == b"FlateDecode"
    {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
        if inflate(&stripped, &mut encoder).is_err() {
            return Ok(());
        }
        let recompressed = encoder.finish()?;
        let best = if recompressed.len() < stripped.len() {
            recompressed
        } else {
            stripped
        };
        if best.len() >= original_len {
            return Ok(());
        }
        (
            best,
            vec![b"FlateDecode".to_vec()],
            remaining_parms.to_vec(),
        )
    } else {
        if stripped.len() >= original_len {
            return Ok(());
        }
        (
            stripped,
            remaining_filters.to_vec(),
            remaining_parms.to_vec(),
        )
    };

    if let Some(Object::Stream(stream)) = doc.objects.get_mut(&id) {
        apply_remaining_filters(&mut stream.dict, &new_filters, &new_parms);
        stream.set_content(new_content);
    }
    Ok(())
}

// lopdf's permissive decoder can return an empty or partial buffer on
// corruption. Never certify or recompress a truncated Flate payload.
fn inflate(data: &[u8], output: &mut impl Write) -> Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let mut decoder = Decompress::new(true);
    let mut buffer = [0; 16384];
    loop {
        let start = decoder.total_in() as usize;
        let before = decoder.total_out();
        let status = decoder.decompress(&data[start..], &mut buffer, FlushDecompress::None)?;
        if decoder.total_out() > MAX_DECOMPRESSED_PDF_STREAM_BYTES as u64 {
            return Err("Flate stream exceeds decompression limit".into());
        }
        let produced = (decoder.total_out() - before) as usize;
        output.write_all(&buffer[..produced])?;
        if status == Status::StreamEnd {
            return Ok(());
        }
        if produced == 0 && start == decoder.total_in() as usize {
            return Err("Incomplete Flate stream".into());
        }
    }
}
