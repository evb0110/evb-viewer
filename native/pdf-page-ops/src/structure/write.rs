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
    for chunk in packed.chunks(ObjectStream::builder().get_max_objects()) {
        last = last.checked_add(1).ok_or("PDF object id overflow")?;
        let mut pack = ObjectStream::builder().build();
        // Document's BTreeMap and lopdf's pack both use object id order.
        for (i, &(id, obj)) in chunk.iter().enumerate() {
            entries.push((id, (2, u64::from(last), u16::try_from(i)?)));
            pack.add_object(id, obj.clone())?;
        }
        entries.push(((last, 0), (1, out.offset, 0)));
        crate::write_indirect_object(&mut out, (last, 0), &pack.to_stream_object()?.into())?;
    }
    write_xref(doc, entries, last, out.offset, &mut out)
}

fn write_raw_stream_object<S: ByteSource>(
    out: &mut impl Write,
    id: ObjectId,
    dict: &Dictionary,
    reals: &Reals,
    source: &S,
    offset: u64,
    len: u64,
) -> Result<()> {
    let mut dict = dict.clone();
    dict.set("Length", i64::try_from(len)?);
    if reals.contains_key(&id) {
        let mut header = Vec::new();
        write_indirect_object_with_spelling(
            &mut header,
            id,
            &Object::Dictionary(dict),
            |path, value| lookup_real_spelling(reals, id, path, value),
        )?;
        let prefix = header
            .strip_suffix(b"\nendobj\n")
            .or_else(|| header.strip_suffix(b"endobj\n"))
            .ok_or("Unexpected dictionary serialization")?;
        out.write_all(prefix)?;
    } else {
        writeln!(out, "{} {} obj", id.0, id.1)?;
        crate::write_direct_dictionary(out, &dict)?;
    }
    out.write_all(b"\nstream\n")?;
    source
        .copy_range(offset, len, out)
        .map_err(io_domain_error)?;
    out.write_all(b"\nendstream\nendobj\n")?;
    Ok(())
}

pub(super) fn save_modern_indexed<S: ByteSource>(
    doc: &Document,
    reals: &Reals,
    source: &S,
    raw: impl Fn(ObjectId) -> Option<(u64, u64)>,
    recompress_streams: bool,
    output: &mut impl Write,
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
                    reals,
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
    for chunk in packed.chunks(ObjectStream::builder().get_max_objects()) {
        last = last.checked_add(1).ok_or("PDF object id overflow")?;
        let mut pack = ObjectStream::builder().build();
        for (i, &(id, obj)) in chunk.iter().enumerate() {
            entries.push((id, (2, u64::from(last), u16::try_from(i)?)));
            pack.add_object(id, obj.clone())?;
        }
        entries.push(((last, 0), (1, out.offset, 0)));
        crate::write_indirect_object(&mut out, (last, 0), &pack.to_stream_object()?.into())?;
    }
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
