use super::*;
use crate::{
    lookup_real_spelling, write_document, write_indirect_object_with_spelling, Reader, SourcePdf,
    TargetedLoader,
};
use evb_pdf_reader::pdf_writer::consecutive_object_runs;
use lopdf::{dictionary, ObjectStream};

fn has_real(object: &Object) -> bool {
    match object {
        Object::Real(_) => true,
        Object::Array(a) => a.iter().any(has_real),
        Object::Dictionary(d) => d.iter().any(|(_, v)| has_real(v)),
        Object::Stream(s) => s.dict.iter().any(|(_, v)| has_real(v)),
        _ => false,
    }
}

// lopdf stores reals as f32. Even a 0.000027 pt change to a MediaBox
// changes Poppler's sampling of full-page scans. Recover original tokens
// from the indexed reader only for objects containing real numbers.
pub(super) fn spellings(bytes: &[u8], doc: &Document) -> Result<Reals> {
    // An object the repair added is in no index and keeps lopdf's numbers.
    let mut objects = doc
        .objects
        .iter()
        .filter(|(id, o)| has_real(o) && doc.reference_table.get(id.0).is_some())
        .peekable();
    if objects.peek().is_none() {
        return Ok(Reals::new());
    }
    // Reuse the reconstructed index when the source pointer is damaged.
    // The appended index is private to the decimal reader, never published.
    let repaired;
    let bytes = if doc.xref_recovery.is_some() {
        let mut entries = Vec::new();
        for (&n, entry) in &doc.reference_table.entries {
            match *entry {
                XrefEntry::Normal { offset, generation } => {
                    entries.push(((n, generation), (1, u64::from(offset), generation)))
                }
                XrefEntry::Compressed { container, index } => {
                    entries.push(((n, 0), (2, u64::from(container), index)))
                }
                _ => {}
            }
        }
        let mut copy = bytes.to_vec();
        copy.push(b'\n');
        let start = copy.len() as u64;
        write_xref(doc, entries, doc.max_id, start, None, &mut copy)?;
        repaired = copy;
        repaired.as_slice()
    } else {
        bytes
    };
    let reader = Reader::new(bytes, bytes.len() as u64)?;
    let index = reader.index()?;
    let mut loader = TargetedLoader::new(&reader, &index);
    for (&id, _) in objects {
        loader.ensure_object(id)?;
    }
    Ok(
        SourcePdf::from_targeted_parts_pub(loader.into_parts(), bytes, bytes.len() as u64)
            .take_reals(),
    )
}

pub(super) fn save_with_streams<'a, S: ByteSource + 'a>(
    doc: &Document,
    reals: &Reals,
    raw: impl Fn(ObjectId) -> Option<(&'a S, u64, u64)>,
    output: &mut impl Write,
) -> Result<()> {
    let output = io::BufWriter::with_capacity(1 << 20, output);
    write_document(
        doc,
        raw,
        |id, path, value| lookup_real_spelling(reals, id, path, value),
        output,
    )?;
    Ok(())
}

pub(super) fn save(
    doc: &Document,
    reals: &Reals,
    modern: bool,
    output: &mut impl Write,
) -> Result<()> {
    let output = io::BufWriter::new(output);
    if !modern {
        write_document::<&[u8], _>(
            doc,
            |_| None,
            |id, path, value| lookup_real_spelling(reals, id, path, value),
            output,
        )?;
        return Ok(());
    }
    // ObjectStream serializes its members with f32. Keep objects with
    // higher-precision tokens outside the packs, like streams and nonzero
    // generations, and write them through the spelling-aware serializer.
    let mut out = Count {
        sink: output,
        offset: 0,
    };
    let version = doc.version.as_str().max("1.5");
    writeln!(out, "%PDF-{version}")?;
    out.write_all(b"%\xE2\xE3\xCF\xD3\n")?;
    let mut entries = Vec::new();
    let mut packed = Vec::new();
    let mut last = doc.max_id;
    for (&id, obj) in &doc.objects {
        if !reals.contains_key(&id) && ObjectStream::can_be_compressed(id, obj, doc) {
            packed.push((id, obj));
        } else {
            entries.push((id, (1, out.offset, id.1)));
            write_indirect_object_with_spelling(&mut out, id, obj, |path, value| {
                lookup_real_spelling(reals, id, path, value)
            })?;
        }
    }
    write_object_streams(&packed, &mut last, &mut entries, &mut out)?;
    write_xref(doc, entries, last, out.offset, None, &mut out)
}

fn write_object_streams(
    packed: &[(ObjectId, &Object)],
    last: &mut u32,
    entries: &mut Vec<XrefRow>,
    out: &mut Count<impl Write>,
) -> Result<()> {
    let max_objects = ObjectStream::builder().get_max_objects();
    #[cfg(not(target_family = "wasm"))]
    if packed.len() > max_objects {
        use rayon::prelude::*;

        let chunks: Vec<&[(ObjectId, &Object)]> = packed.chunks(max_objects).collect();
        let mut pack_ids = Vec::with_capacity(chunks.len());
        for _ in 0..chunks.len() {
            *last = last.checked_add(1).ok_or("PDF object id overflow")?;
            pack_ids.push(*last);
        }
        let built: Vec<std::result::Result<Stream, String>> = chunks
            .par_iter()
            .map(|chunk| {
                let mut pack = ObjectStream::builder().build();
                for &(id, obj) in *chunk {
                    pack.add_object(id, obj.clone())
                        .map_err(|e| e.to_string())?;
                }
                pack.to_stream_object().map_err(|e| e.to_string())
            })
            .collect();
        for ((chunk, pack_id), stream_res) in chunks.into_iter().zip(pack_ids).zip(built) {
            let stream = stream_res.map_err(Box::<dyn std::error::Error>::from)?;
            for (i, &(id, _)) in chunk.iter().enumerate() {
                entries.push((id, (2, u64::from(pack_id), u16::try_from(i)?)));
            }
            entries.push(((pack_id, 0), (1, out.offset, 0)));
            crate::write_indirect_object(out, (pack_id, 0), &stream.into())?;
        }
        return Ok(());
    }

    for chunk in packed.chunks(max_objects) {
        *last = last.checked_add(1).ok_or("PDF object id overflow")?;
        let mut pack = ObjectStream::builder().build();
        // Document's BTreeMap and lopdf's pack both use object id order.
        for (i, &(id, obj)) in chunk.iter().enumerate() {
            entries.push((id, (2, u64::from(*last), u16::try_from(i)?)));
            pack.add_object(id, obj.clone())?;
        }
        entries.push(((*last, 0), (1, out.offset, 0)));
        crate::write_indirect_object(out, (*last, 0), &pack.to_stream_object()?.into())?;
    }
    Ok(())
}

/// Writes a stream whose data `source` holds at `offset`.
fn write_raw_stream_object<'s, S: ByteSource>(
    out: &mut impl Write,
    id: ObjectId,
    dict: &Dictionary,
    spelling: impl Fn(&[u8], f32) -> Option<&'s str>,
    source: &S,
    offset: u64,
    len: u64,
) -> Result<()> {
    let mut dict = dict.clone();
    dict.set("Length", i64::try_from(len)?);
    writeln!(out, "{} {} obj", id.0, id.1)?;
    out.write_all(&direct_object(id, &Object::Dictionary(dict), spelling)?)?;
    out.write_all(b"\nstream\n")?;
    source
        .copy_range(offset, len, out)
        .map_err(io_domain_error)?;
    out.write_all(b"\nendstream\nendobj\n")?;
    Ok(())
}

/// `object` as it stands between `obj` and `endobj`.
fn direct_object<'s>(
    id: ObjectId,
    object: &Object,
    spelling: impl Fn(&[u8], f32) -> Option<&'s str>,
) -> Result<Vec<u8>> {
    let mut written = Vec::new();
    write_indirect_object_with_spelling(&mut written, id, object, spelling)?;
    let head = format!("{} {} obj\n", id.0, id.1);
    written
        .strip_prefix(head.as_bytes())
        .and_then(|object| object.strip_suffix(b"\nendobj\n"))
        .map(<[u8]>::to_vec)
        .ok_or_else(|| "Unexpected object serialization".into())
}

/// The most decoded bytes of an object stream. Readers decode one whole, and
/// this crate's own refuses one above `MAX_DECOMPRESSED_PDF_STREAM_BYTES`.
const MAX_PACK_BYTES: usize = 4 * 1024 * 1024;
/// The most bytes a member adds besides its own: its number and offset in the
/// header, and a line end.
const MAX_PACK_ENTRY_BYTES: usize = 24;
/// Decoded bytes of the object streams that are held to be compressed together.
const PACK_BATCH_BYTES: usize = 32 * 1024 * 1024;

/// An object stream being filled.
#[derive(Default)]
struct Pack {
    ids: Vec<ObjectId>,
    header: Vec<u8>,
    members: Vec<u8>,
}

impl Pack {
    fn len(&self) -> usize {
        self.header.len() + self.members.len()
    }

    fn add(&mut self, id: ObjectId, member: &[u8]) -> Result<()> {
        write!(self.header, "{} {} ", id.0, self.members.len())?;
        self.members.extend(member);
        self.members.push(b'\n');
        self.ids.push(id);
        Ok(())
    }

    fn compressed(mut self) -> lopdf::Result<Stream> {
        let dictionary = dictionary! {
            "Type" => "ObjStm",
            "N" => self.ids.len() as i64,
            "First" => self.header.len() as i64,
        };
        self.header.append(&mut self.members);
        let mut stream = Stream::new(dictionary, self.header);
        stream.compress()?;
        Ok(stream)
    }
}

/// Compresses and writes `packs`, and leaves it empty.
fn write_packs(
    packs: &mut Vec<Pack>,
    last: &mut u32,
    entries: &mut Vec<XrefRow>,
    out: &mut Count<impl Write>,
) -> Result<()> {
    let mut numbers = Vec::with_capacity(packs.len());
    for pack in packs.iter() {
        *last = last.checked_add(1).ok_or("PDF object id overflow")?;
        numbers.push(*last);
        for (index, &id) in pack.ids.iter().enumerate() {
            entries.push((id, (2, u64::from(*last), u16::try_from(index)?)));
        }
    }
    #[cfg(not(target_family = "wasm"))]
    let streams = {
        use rayon::prelude::*;

        packs
            .par_drain(..)
            .map(Pack::compressed)
            .collect::<lopdf::Result<Vec<_>>>()?
    };
    #[cfg(target_family = "wasm")]
    let streams = packs
        .drain(..)
        .map(Pack::compressed)
        .collect::<lopdf::Result<Vec<_>>>()?;
    for (number, stream) in numbers.into_iter().zip(streams) {
        entries.push(((number, 0), (1, out.offset, 0)));
        crate::write_indirect_object(out, (number, 0), &stream.into())?;
    }
    Ok(())
}

/// Writes `document` as `write_document` does, but with every object that may
/// go there packed into compressed object streams.
/// An object too large for one stays loose.
pub(crate) fn write_packed_document<'a, 's, S: ByteSource + 'a, W: Write>(
    document: &Document,
    raw: impl Fn(ObjectId) -> Option<(&'a S, u64, u64)>,
    spelling: impl Fn(ObjectId, &[u8], f32) -> Option<&'s str>,
    output: W,
) -> Result<W> {
    let mut out = Count {
        sink: output,
        offset: 0,
    };
    writeln!(out, "%PDF-{}", document.version.as_str().max("1.5"))?;
    out.write_all(b"%\xE2\xE3\xCF\xD3\n")?;
    let mut entries = Vec::new();
    let mut packed = Vec::new();
    for (&id, object) in &document.objects {
        if ObjectStream::can_be_compressed(id, object, document) {
            packed.push((id, object));
            continue;
        }
        entries.push((id, (1, out.offset, id.1)));
        let spelling = |path: &[u8], value| spelling(id, path, value);
        let source = object
            .as_stream()
            .ok()
            .filter(|stream| stream.content.is_empty())
            .and_then(|stream| Some((&stream.dict, raw(id)?)));
        match source {
            Some((dict, (source, offset, len))) => {
                write_raw_stream_object(&mut out, id, dict, spelling, source, offset, len)?;
            }
            None => write_indirect_object_with_spelling(&mut out, id, object, spelling)?,
        }
    }
    let mut last = document
        .objects
        .keys()
        .next_back()
        .map_or(document.max_id, |id| id.0.max(document.max_id));
    let max_members = ObjectStream::builder().get_max_objects();
    let mut packs = Vec::new();
    let mut waiting = 0;
    let mut pack = Pack::default();
    for (id, object) in packed {
        let spelling = |path: &[u8], value| spelling(id, path, value);
        let member = direct_object(id, object, spelling)?;
        if member.len() + MAX_PACK_ENTRY_BYTES > MAX_PACK_BYTES {
            entries.push((id, (1, out.offset, id.1)));
            write_indirect_object_with_spelling(&mut out, id, object, spelling)?;
            continue;
        }
        if pack.ids.len() == max_members
            || pack.len() + member.len() + MAX_PACK_ENTRY_BYTES > MAX_PACK_BYTES
        {
            waiting += pack.len();
            packs.push(std::mem::take(&mut pack));
            if waiting >= PACK_BATCH_BYTES {
                write_packs(&mut packs, &mut last, &mut entries, &mut out)?;
                waiting = 0;
            }
        }
        pack.add(id, &member)?;
    }
    if !pack.ids.is_empty() {
        packs.push(pack);
    }
    write_packs(&mut packs, &mut last, &mut entries, &mut out)?;
    write_xref(document, entries, last, out.offset, None, &mut out)?;
    Ok(out.sink)
}

pub(super) fn save_modern_indexed<S: ByteSource, W: Write>(
    doc: &Document,
    reals: &Reals,
    trailer_reals: Option<&Reals>,
    source: &S,
    raw: impl Fn(ObjectId) -> Option<(u64, u64)>,
    recompress_streams: bool,
    output: &mut W,
) -> Result<()> {
    let output = io::BufWriter::with_capacity(1 << 20, output);
    let mut out = Count {
        sink: output,
        offset: 0,
    };
    let version = doc.version.as_str().max("1.5");
    writeln!(out, "%PDF-{version}")?;
    out.write_all(b"%\xE2\xE3\xCF\xD3\n")?;
    let mut entries = Vec::new();
    let mut packed = Vec::new();
    let mut last = doc.max_id;
    #[cfg(not(target_family = "wasm"))]
    if recompress_streams {
        use rayon::prelude::*;

        const RECOMPRESS_BATCH_BYTES: usize = 32 * 1024 * 1024;
        const RECOMPRESS_BATCH_STREAMS: usize = 64;

        enum PendingItem<'d> {
            RecompressSource {
                id: ObjectId,
                dict: &'d Dictionary,
                kind: RecompressStreamKind,
                raw: Vec<u8>,
                offset: u64,
                raw_len: u64,
            },
            RecompressLoaded {
                id: ObjectId,
                stream: &'d Stream,
                kind: RecompressStreamKind,
            },
            RawStream {
                id: ObjectId,
                dict: &'d Dictionary,
                offset: u64,
                raw_len: u64,
            },
            Direct {
                id: ObjectId,
                obj: &'d Object,
            },
        }

        let mut batch: Vec<PendingItem<'_>> = Vec::new();
        let mut batch_recompress_count = 0usize;
        let mut batch_bytes = 0usize;

        let flush_batch = |batch: &mut Vec<PendingItem<'_>>,
                           entries: &mut Vec<XrefRow>,
                           out: &mut Count<io::BufWriter<&mut W>>|
         -> Result<()> {
            if batch.is_empty() {
                return Ok(());
            }
            let mut job_indices = Vec::new();
            for (idx, item) in batch.iter().enumerate() {
                if matches!(
                    item,
                    PendingItem::RecompressSource { .. } | PendingItem::RecompressLoaded { .. }
                ) {
                    job_indices.push(idx);
                }
            }
            let run_item = |item: &PendingItem<'_>| match item {
                PendingItem::RecompressSource {
                    dict, kind, raw, ..
                } => recompress_stream_bytes(doc, dict, kind, raw),
                PendingItem::RecompressLoaded { stream, kind, .. } => {
                    recompress_stream_bytes(doc, &stream.dict, kind, &stream.content)
                }
                _ => unreachable!(),
            };
            let job_results: Vec<(usize, std::result::Result<Option<Stream>, String>)> =
                if job_indices.len() <= 1 {
                    job_indices
                        .into_iter()
                        .map(|idx| (idx, run_item(&batch[idx])))
                        .collect()
                } else {
                    job_indices
                        .into_par_iter()
                        .map(|idx| (idx, run_item(&batch[idx])))
                        .collect()
                };
            let mut results_iter = job_results.into_iter().peekable();
            for (idx, item) in batch.drain(..).enumerate() {
                match item {
                    PendingItem::RecompressSource {
                        id,
                        dict,
                        offset,
                        raw_len,
                        ..
                    } => {
                        let (job_idx, res) = results_iter.next().expect("job result aligned");
                        debug_assert_eq!(job_idx, idx);
                        entries.push((id, (1, out.offset, id.1)));
                        if let Some(recompressed) =
                            res.map_err(Box::<dyn std::error::Error>::from)?
                        {
                            write_indirect_object_with_spelling(
                                out,
                                id,
                                &Object::Stream(recompressed),
                                |path, value| lookup_real_spelling(reals, id, path, value),
                            )?;
                        } else {
                            write_raw_stream_object(
                                out,
                                id,
                                dict,
                                |path, value| lookup_real_spelling(reals, id, path, value),
                                source,
                                offset,
                                raw_len,
                            )?;
                        }
                    }
                    PendingItem::RecompressLoaded { id, stream, .. } => {
                        let (_, res) = results_iter.next().expect("job result aligned");
                        entries.push((id, (1, out.offset, id.1)));
                        if let Some(updated) = res.map_err(Box::<dyn std::error::Error>::from)? {
                            write_indirect_object_with_spelling(
                                out,
                                id,
                                &Object::Stream(updated),
                                |path, value| lookup_real_spelling(reals, id, path, value),
                            )?;
                        } else {
                            write_indirect_object_with_spelling(
                                out,
                                id,
                                &Object::Stream(stream.clone()),
                                |path, value| lookup_real_spelling(reals, id, path, value),
                            )?;
                        }
                    }
                    PendingItem::RawStream {
                        id,
                        dict,
                        offset,
                        raw_len,
                    } => {
                        entries.push((id, (1, out.offset, id.1)));
                        write_raw_stream_object(
                            out,
                            id,
                            dict,
                            |path, value| lookup_real_spelling(reals, id, path, value),
                            source,
                            offset,
                            raw_len,
                        )?;
                    }
                    PendingItem::Direct { id, obj } => {
                        entries.push((id, (1, out.offset, id.1)));
                        write_indirect_object_with_spelling(out, id, obj, |path, value| {
                            lookup_real_spelling(reals, id, path, value)
                        })?;
                    }
                }
            }
            Ok(())
        };

        for (&id, obj) in &doc.objects {
            if !reals.contains_key(&id) && ObjectStream::can_be_compressed(id, obj, doc) {
                packed.push((id, obj));
                continue;
            }
            if let Object::Stream(stream) = obj {
                if let Some((offset, raw_len)) = raw(id) {
                    if let Some(kind) = classify_recompress_stream(doc, &stream.dict) {
                        let len_usize = usize::try_from(raw_len)?;
                        let mut buf = vec![0u8; len_usize];
                        if len_usize > 0 {
                            source.read_at(offset, &mut buf).map_err(io_domain_error)?;
                        }
                        batch_bytes = batch_bytes.saturating_add(len_usize);
                        batch_recompress_count += 1;
                        batch.push(PendingItem::RecompressSource {
                            id,
                            dict: &stream.dict,
                            kind,
                            raw: buf,
                            offset,
                            raw_len,
                        });
                    } else {
                        batch.push(PendingItem::RawStream {
                            id,
                            dict: &stream.dict,
                            offset,
                            raw_len,
                        });
                    }
                } else if let Some(kind) = classify_recompress_stream(doc, &stream.dict) {
                    batch_bytes = batch_bytes.saturating_add(stream.content.len());
                    batch_recompress_count += 1;
                    batch.push(PendingItem::RecompressLoaded { id, stream, kind });
                } else {
                    batch.push(PendingItem::Direct { id, obj });
                }
            } else {
                batch.push(PendingItem::Direct { id, obj });
            }
            if batch_recompress_count >= RECOMPRESS_BATCH_STREAMS
                || batch_bytes >= RECOMPRESS_BATCH_BYTES
            {
                flush_batch(&mut batch, &mut entries, &mut out)?;
                batch_recompress_count = 0;
                batch_bytes = 0;
            }
        }
        flush_batch(&mut batch, &mut entries, &mut out)?;
        write_object_streams(&packed, &mut last, &mut entries, &mut out)?;
        return write_xref(doc, entries, last, out.offset, trailer_reals, &mut out);
    }

    for (&id, obj) in &doc.objects {
        if !reals.contains_key(&id) && ObjectStream::can_be_compressed(id, obj, doc) {
            packed.push((id, obj));
            continue;
        }
        entries.push((id, (1, out.offset, id.1)));
        if let Object::Stream(stream) = obj {
            if let Some((offset, raw_len)) = raw(id) {
                if recompress_streams {
                    if let Some(recompressed) =
                        recompress_source_stream(doc, stream, source, offset, raw_len)?
                    {
                        write_indirect_object_with_spelling(
                            &mut out,
                            id,
                            &Object::Stream(recompressed),
                            |path, value| lookup_real_spelling(reals, id, path, value),
                        )?;
                        continue;
                    }
                }
                write_raw_stream_object(
                    &mut out,
                    id,
                    &stream.dict,
                    |path, value| lookup_real_spelling(reals, id, path, value),
                    source,
                    offset,
                    raw_len,
                )?;
                continue;
            }
            if recompress_streams {
                if let Some(updated) = recompress_loaded_stream(doc, stream)? {
                    write_indirect_object_with_spelling(
                        &mut out,
                        id,
                        &Object::Stream(updated),
                        |path, value| lookup_real_spelling(reals, id, path, value),
                    )?;
                    continue;
                }
            }
        }
        write_indirect_object_with_spelling(&mut out, id, obj, |path, value| {
            lookup_real_spelling(reals, id, path, value)
        })?;
    }
    write_object_streams(&packed, &mut last, &mut entries, &mut out)?;
    write_xref(doc, entries, last, out.offset, trailer_reals, &mut out)
}

/// Trailer dictionary keys owned by the cross-reference container or
/// encryption metadata rather than document-level trailer payload.
pub(super) const MECHANICAL_TRAILER_KEYS: &[&[u8]] = &[
    b"Type",
    b"Size",
    b"Prev",
    b"XRefStm",
    b"W",
    b"Index",
    b"Filter",
    b"DecodeParms",
    b"Length",
    b"F",
    b"FFilter",
    b"FDecodeParms",
    b"DL",
    b"Encrypt",
];

pub(super) fn is_mechanical_trailer_key(key: &[u8]) -> bool {
    MECHANICAL_TRAILER_KEYS.contains(&key)
}

type XrefRow = (ObjectId, (u8, u64, u16));

fn write_xref(
    doc: &Document,
    mut entries: Vec<XrefRow>,
    last: u32,
    start: u64,
    trailer_reals: Option<&Reals>,
    out: &mut impl Write,
) -> Result<()> {
    let xref = last.checked_add(1).ok_or("PDF object id overflow")?;
    entries.push(((0, 0), (0, 0, u16::MAX)));
    entries.push(((xref, 0), (1, start, 0)));
    entries.sort_unstable_by_key(|(id, _)| *id);
    let mut index = Vec::new();
    let mut rows = Vec::new();
    for run in consecutive_object_runs(&entries) {
        index.push(Object::Integer(i64::from(run[0].0 .0)));
        index.push(Object::Integer(run.len() as i64));
        for (_, (kind, offset, gen)) in run {
            rows.push(*kind);
            rows.extend(offset.to_be_bytes());
            rows.extend(gen.to_be_bytes());
        }
    }
    let mut trailer = dictionary! {
        "Type" => "XRef",
        "Size" => i64::from(xref) + 1,
        "W" => vec![1.into(), 8.into(), 2.into()],
        "Index" => index,
    };
    if trailer_reals.is_some() {
        for (key, value) in doc.trailer.iter() {
            if !is_mechanical_trailer_key(key) {
                trailer.set(key.clone(), value.clone());
            }
        }
    } else {
        for key in [b"Root".as_slice(), b"Info", b"ID"] {
            if let Ok(value) = doc.trailer.get(key) {
                trailer.set(key, value.clone());
            }
        }
    }
    let mut stream = Stream::new(trailer, rows);
    stream.compress()?;
    write_indirect_object_with_spelling(out, (xref, 0), &stream.into(), |path, value| {
        trailer_reals.and_then(|reals| lookup_real_spelling(reals, (1, 0), path, value))
    })?;
    writeln!(out, "startxref\n{start}\n%%EOF")?;
    out.flush()?;
    Ok(())
}

struct Count<W> {
    sink: W,
    offset: u64,
}

impl<W: Write> Write for Count<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.sink.write(bytes)?;
        self.offset += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}
