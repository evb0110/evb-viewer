//! Whole-document operations over immutable inputs. Only output-producing
//! operations write to the sink. The caller owns publication of that sink.
use crate::{
    load_policy::*, parse_complete_content_with_inline_images, NativeError, NativeErrorCode,
    PageTreeResolver, Result,
};
use flate2::{write::ZlibEncoder, Compression, Decompress, FlushDecompress, Status};
use lopdf::{xref::XrefEntry, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use ts_rs::TS;

mod pages;
mod write;

type Reals = std::collections::HashMap<ObjectId, crate::RealSpellings>;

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
    let mut warnings = Vec::new();
    let mut reals = Reals::new();
    let (mut doc, pages) = match operation {
        Operation::AssemblePages {
            primary,
            selections,
            coalesce,
        } => pages::assemble(
            inputs,
            *primary,
            selections,
            *coalesce,
            &mut warnings,
            &mut reals,
        )?,
        _ => {
            let [input] = inputs else {
                return Err("Expected one PDF input".into());
            };
            load(input, &mut warnings)?
        }
    };
    let page_count = u32::try_from(pages.len())?;
    match operation {
        Operation::PageCount => {}
        Operation::Inspect { objects } => {
            check(&doc, &pages, &mut warnings)?;
            for object in objects {
                inspect(&doc, object)?;
            }
        }
        Operation::Check => check(&doc, &pages, &mut warnings)?,
        _ => {
            assert_plaintext_base(&doc, "Cannot rewrite an encrypted PDF")?;
            if !matches!(operation, Operation::AssemblePages { .. }) {
                reals = write::spellings(inputs[0], &doc)?;
            }
            if let Operation::Rotate { rotations } = operation {
                pages::rotate(&mut doc, &pages, rotations)?;
            }
            if !matches!(operation, Operation::ConformanceRepair) {
                doc.prune_objects();
            }
            // A full save regenerates these containers. Their old numbers and
            // those of pruned objects must not inflate the new trailer /Size.
            doc.objects.retain(|_, obj| {
                !matches!(obj.type_name(), Ok(b"XRef" | b"ObjStm" | b"Linearized"))
            });
            doc.max_id = doc.objects.keys().next_back().ok_or("Empty PDF")?.0;
            if doc.max_id == u32::MAX {
                return Err("PDF object id overflow".into());
            }
            if matches!(operation, Operation::OptimizeRewrite { recompress: true }) {
                for object in doc.objects.values_mut() {
                    if let Object::Stream(stream) = object {
                        recompress(stream)?;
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
        }
    }
    Ok(Report {
        page_count,
        warnings,
    })
}

fn inspect(doc: &Document, reference: &str) -> Result<()> {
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
    let id = (
        number.parse().map_err(|_| invalid())?,
        generation.parse().map_err(|_| invalid())?,
    );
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
    if doc.is_encrypted() || doc.trailer.has(b"Encrypt") {
        return Err("Encrypted PDF requires a password".into());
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
    Ok((
        doc,
        tree.validated_pages().ok_or("Missing page tree")?.to_vec(),
    ))
}

fn check(doc: &Document, pages: &[ObjectId], warnings: &mut Vec<String>) -> Result<()> {
    for (&(number, generation), obj) in &doc.objects {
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
        if filters.first() == Some(&b"FlateDecode".as_slice()) {
            inflate(&stream.content, &mut io::sink())
                .map_err(|e| format!("Cannot decode PDF stream {number} {generation} R: {e}"))?;
            if filters.len() == 1 && !stream.dict.has(b"DecodeParms") {
                continue;
            }
        }
        if filters.iter().all(|f| {
            matches!(
                *f,
                b"FlateDecode"
                    | b"LZWDecode"
                    | b"ASCII85Decode"
                    | b"ASCIIHexDecode"
                    | b"RunLengthDecode"
            )
        }) {
            if let Err(error) = decompressed_stream_with_limit_in_document(
                doc,
                stream,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            ) {
                return Err(
                    format!("Cannot decode PDF stream {number} {generation} R: {error}").into(),
                );
            }
        }
    }
    for (index, &page) in pages.iter().enumerate() {
        let content = page_content_with_limit(doc, page, MAX_DECOMPRESSED_PDF_STREAM_BYTES)?;
        if parse_complete_content_with_inline_images(&content)?
            .0
            .is_err()
        {
            warnings.push(format!("Invalid content on page {}", index + 1));
        }
    }
    Ok(())
}

fn recompress(stream: &mut Stream) -> Result<()> {
    // Rewrap the predicted bytes, leaving DecodeParms (including predictors)
    // intact. Image codecs and compound filter chains stay byte-for-byte.
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    match stream.dict.get(b"Filter") {
        Err(_) | Ok(Object::Null) => {
            if stream.dict.has_type(b"Metadata") || stream.dict.has(b"F") {
                return Ok(());
            }
            encoder.write_all(&stream.content)?;
            stream.dict.set("Filter", "FlateDecode");
        }
        _ if stream
            .filters()
            .is_ok_and(|f| f == [b"FlateDecode".as_slice()]) =>
        {
            inflate(&stream.content, &mut encoder)?;
        }
        _ => return Ok(()),
    }
    stream.set_content(encoder.finish()?);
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
