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
    let mut objects = doc.objects.iter().filter(|(_, o)| has_real(o)).peekable();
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
        write_xref(doc, entries, doc.max_id, start, &mut copy)?;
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
    write_xref(doc, entries, last, out.offset, &mut out)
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

/// Writes `document` as `write_document` does, but with every object that may
/// go there packed into compressed object streams.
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
    let mut packs = Vec::new();
    for chunk in packed.chunks(ObjectStream::builder().get_max_objects()) {
        last = last.checked_add(1).ok_or("PDF object id overflow")?;
        let mut header = Vec::new();
        let mut members = Vec::new();
        for (index, &(id, object)) in chunk.iter().enumerate() {
            entries.push((id, (2, u64::from(last), u16::try_from(index)?)));
            write!(header, "{} {} ", id.0, members.len())?;
            members.extend(direct_object(id, object, |path, value| {
                spelling(id, path, value)
            })?);
            members.push(b'\n');
        }
        let dictionary = dictionary! {
            "Type" => "ObjStm",
            "N" => i64::try_from(chunk.len())?,
            "First" => i64::try_from(header.len())?,
        };
        header.extend(members);
        packs.push((last, Stream::new(dictionary, header)));
    }
    #[cfg(not(target_family = "wasm"))]
    {
        use rayon::prelude::*;

        packs
            .par_iter_mut()
            .try_for_each(|(_, pack)| pack.compress())?;
    }
    #[cfg(target_family = "wasm")]
    for (_, pack) in &mut packs {
        pack.compress()?;
    }
    for (number, pack) in packs {
        entries.push(((number, 0), (1, out.offset, 0)));
        crate::write_indirect_object(&mut out, (number, 0), &pack.into())?;
    }
    write_xref(document, entries, last, out.offset, &mut out)?;
    Ok(out.sink)
}

pub(super) fn save_modern_indexed<S: ByteSource, W: Write>(
    doc: &Document,
    reals: &Reals,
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
        return write_xref(doc, entries, last, out.offset, &mut out);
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
    write_xref(doc, entries, last, out.offset, &mut out)
}

type XrefRow = (ObjectId, (u8, u64, u16));

fn write_xref(
    doc: &Document,
    mut entries: Vec<XrefRow>,
    last: u32,
    start: u64,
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
    let mut trailer = dictionary! {"Type"=>"XRef","Size"=>i64::from(xref)+1,"W"=>vec![1.into(),8.into(),2.into()],"Index"=>index};
    for key in [b"Root".as_slice(), b"Info", b"ID"] {
        if let Ok(value) = doc.trailer.get(key) {
            trailer.set(key, value.clone());
        }
    }
    let mut stream = Stream::new(trailer, rows);
    stream.compress()?;
    crate::write_indirect_object(out, (xref, 0), &stream.into())?;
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
