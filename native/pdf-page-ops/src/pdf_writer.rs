//! Writes a document as one fresh revision. Dictionaries are serialized with
//! lopdf's syntax, each real as its source spelled it while it holds the number
//! read there; a stream held without its data is copied from its source byte
//! range.
use super::*;

/// The largest offset a classic cross-reference entry's ten digits hold.
const MAX_CLASSIC_XREF_OFFSET: u64 = 9_999_999_999;
/// Room left for dictionaries when stream bytes decide the xref form.
const DICTIONARY_BYTES_ALLOWANCE: u64 = 1 << 30;
const FILE_IDENTIFIER_DOMAIN: &[u8] = b"evb-pdf-file-id-v1";

fn extract_permanent_file_id(document: &Document) -> Option<Vec<u8>> {
    let raw = document.trailer.get(b"ID").ok()?;
    let resolved = crate::internal_destinations::deref_local(document, raw)?;
    let first = match resolved {
        Object::Array(items) => {
            crate::internal_destinations::deref_local(document, items.first()?)?
        }
        Object::String(_, _) => resolved,
        _ => return None,
    };
    let Object::String(bytes, _) = first else {
        return None;
    };
    (!bytes.is_empty()).then(|| bytes.clone())
}

fn mint_file_identifier(change_material: &[u8]) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};

    let mut nonce = [0_u8; 16];
    getrandom::fill(&mut nonce).map_err(|error| {
        domain_error(
            NativeErrorCode::NativeFailure,
            format!("Failed to generate PDF file identifier entropy: {error}"),
        )
    })?;
    let mut hasher = Sha256::new();
    hasher.update(FILE_IDENTIFIER_DOMAIN);
    hasher.update(nonce);
    hasher.update((change_material.len() as u64).to_le_bytes());
    hasher.update(change_material);
    Ok(hasher.finalize()[..16].to_vec())
}

/// Builds a direct two-element PDF trailer `/ID` array per ISO 32000-1 §14.4.
/// `Some(primary)` preserves an existing usable permanent first identifier
/// (exact raw bytes, dereferencing indirect unencrypted entries) and mints a
/// fresh 16-byte changing identifier; `None` (or an unusable source `/ID`)
/// mints one fresh 16-byte identifier for both entries.
pub(crate) fn file_identifiers(
    previous: Option<&Document>,
    change_material: &[u8],
) -> Result<Object> {
    let fresh = mint_file_identifier(change_material)?;
    let permanent = previous
        .and_then(extract_permanent_file_id)
        .unwrap_or_else(|| fresh.clone());
    Ok(Object::Array(vec![
        Object::String(permanent, StringFormat::Hexadecimal),
        Object::String(fresh, StringFormat::Hexadecimal),
    ]))
}

pub(crate) fn assign_page_structure_file_id(
    target: &mut Document,
    edit: PageStructureEdit<'_>,
    primary: &Document,
    page_count: u32,
) -> Result<()> {
    let mut material = Vec::new();
    let (tag, previous): (u8, Option<&Document>) = match edit {
        PageStructureEdit::Delete(pages) => {
            for &page in pages {
                material.extend_from_slice(&page.to_le_bytes());
            }
            (1, Some(primary))
        }
        PageStructureEdit::Reorder(pages) => {
            for &page in pages {
                material.extend_from_slice(&page.to_le_bytes());
            }
            (2, Some(primary))
        }
        PageStructureEdit::Insert { after_page } => {
            material.extend_from_slice(&after_page.to_le_bytes());
            (3, Some(primary))
        }
        PageStructureEdit::Extract(pages) => {
            for &page in pages {
                material.extend_from_slice(&page.to_le_bytes());
            }
            (4, None)
        }
        PageStructureEdit::Merge => (5, None),
    };
    material.push(tag);
    material.extend_from_slice(&page_count.to_le_bytes());
    material.extend_from_slice(&target.max_id.to_le_bytes());
    if let Some(existing) = extract_permanent_file_id(primary) {
        material.extend_from_slice(&(existing.len() as u64).to_le_bytes());
        material.extend_from_slice(&existing);
    }
    target
        .trailer
        .set("ID", file_identifiers(previous, &material)?);
    Ok(())
}

#[cfg(test)]
pub(crate) fn mask_trailer_ids(bytes: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i + 3 < out.len() {
        if &out[i..i + 3] == b"/ID" {
            let mut cursor = i + 3;
            while out.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                cursor += 1;
            }
            if out.get(cursor) == Some(&b'[') {
                cursor += 1;
                let mut spans = Vec::new();
                for _ in 0..2 {
                    while out.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                        cursor += 1;
                    }
                    if out.get(cursor) != Some(&b'<') {
                        break;
                    }
                    let start = cursor + 1;
                    let Some(rel_end) = out[start..].iter().position(|&b| b == b'>') else {
                        break;
                    };
                    if !out[start..start + rel_end]
                        .iter()
                        .all(|b| b.is_ascii_hexdigit())
                    {
                        break;
                    }
                    spans.push((start, start + rel_end));
                    cursor = start + rel_end + 1;
                }
                while out.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                    cursor += 1;
                }
                if spans.len() == 2 && out.get(cursor) == Some(&b']') {
                    for (start, end) in spans {
                        out[start..end].fill(b'0');
                    }
                    i = cursor + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
pub(crate) fn assert_pdf_eq(left: &[u8], right: &[u8]) {
    assert_eq!(mask_trailer_ids(left), mask_trailer_ids(right));
}

struct Counting<W> {
    inner: W,
    written: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buffer)?;
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Writes `document`; `raw(id)` names the source range of a stream that the
/// document holds as a dictionary with an empty body, and `spelling(id, path,
/// value)` the source token of the real at `path` in object `id`.
pub(crate) fn write_document<'a, 's, S: ByteSource + 'a, W: Write>(
    document: &Document,
    raw: impl Fn(ObjectId) -> Option<(&'a S, u64, u64)>,
    spelling: impl Fn(ObjectId, &[u8], f32) -> Option<&'s str>,
    output: W,
) -> Result<W> {
    let stream_len = |id: &ObjectId, stream: &Stream| match raw(*id) {
        Some((_, _, len)) if stream.content.is_empty() => len,
        _ => stream.content.len() as u64,
    };
    let stream_bytes = document
        .objects
        .iter()
        .filter_map(|(id, object)| object.as_stream().ok().map(|stream| stream_len(id, stream)))
        .sum::<u64>();
    let xref_stream = stream_bytes + DICTIONARY_BYTES_ALLOWANCE > MAX_CLASSIC_XREF_OFFSET;
    let version = if xref_stream && document.version.as_str() < "1.5" {
        "1.5"
    } else {
        document.version.as_str()
    };
    let mut out = Counting {
        inner: output,
        written: 0,
    };
    writeln!(out, "%PDF-{version}")?;
    out.write_all(b"%\xE2\xE3\xCF\xD3\n")?;
    let mut offsets = Vec::with_capacity(document.objects.len() + 1);
    let mut path = Vec::new();
    for (id, object) in &document.objects {
        let real = |path: &[u8], value| spelling(*id, path, value);
        let mut lookup = SpellingLookup {
            path: &mut path,
            lookup: &real,
        };
        offsets.push((*id, out.written));
        writeln!(out, "{} {} obj", id.0, id.1)?;
        if let Object::Stream(stream) = object {
            write_stream_dictionary(
                &mut out,
                &stream.dict,
                i64::try_from(stream_len(id, stream))?,
                Some(&mut lookup),
            )?;
            out.write_all(b"stream\n")?;
            match raw(*id).filter(|_| stream.content.is_empty()) {
                Some((source, offset, len)) => {
                    source.copy_range(offset, len, &mut out.inner)?;
                    out.written += len;
                }
                None => out.write_all(&stream.content)?,
            }
            out.write_all(b"\nendstream")?;
        } else {
            write_object(&mut out, object, Some(&mut lookup))?;
        }
        out.write_all(b"\nendobj\n")?;
    }
    let size = document
        .max_id
        .max(offsets.last().map_or(0, |(id, _)| id.0))
        + 1;
    let xref_offset = out.written;
    let mut trailer = Dictionary::new();
    for key in [b"Root".as_slice(), b"Info", b"ID"] {
        if let Ok(value) = document.trailer.get(key) {
            trailer.set(key.to_vec(), value.clone());
        }
    }
    if xref_stream {
        offsets.push(((size, 0), xref_offset));
        let mut content = Vec::with_capacity((offsets.len() + 1) * 11);
        content.extend_from_slice(&[0; 9]);
        content.extend_from_slice(&u16::MAX.to_be_bytes());
        let mut index = vec![Object::Integer(0), Object::Integer(1)];
        for run in consecutive_object_runs(&offsets) {
            index.extend([
                Object::Integer(i64::from(run[0].0 .0)),
                Object::Integer(run.len() as i64),
            ]);
            for (id, offset) in run {
                content.push(1);
                content.extend_from_slice(&offset.to_be_bytes());
                content.extend_from_slice(&id.1.to_be_bytes());
            }
        }
        trailer.set("Type", Object::Name(b"XRef".to_vec()));
        trailer.set("Size", i64::from(size) + 1);
        trailer.set("W", vec![1.into(), 8.into(), 2.into()]);
        trailer.set("Index", index);
        trailer.set("Length", content.len() as i64);
        writeln!(out, "{size} 0 obj")?;
        write_dictionary(&mut out, &trailer, None)?;
        out.write_all(b"stream\n")?;
        out.write_all(&content)?;
        out.write_all(b"\nendstream\nendobj\n")?;
    } else {
        if xref_offset > MAX_CLASSIC_XREF_OFFSET {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "PDF output outgrew its classic cross-reference table",
            ));
        }
        out.write_all(b"xref\n0 1\n0000000000 65535 f \n")?;
        for run in consecutive_object_runs(&offsets) {
            writeln!(out, "{} {}", run[0].0 .0, run.len())?;
            for (id, offset) in run {
                writeln!(out, "{offset:010} {:05} n ", id.1)?;
            }
        }
        trailer.set("Size", i64::from(size));
        out.write_all(b"trailer\n")?;
        write_dictionary(&mut out, &trailer, None)?;
        out.write_all(b"\n")?;
    }
    write!(out, "startxref\n{xref_offset}\n%%EOF\n")?;
    out.flush()?;
    Ok(out.inner)
}

/// Serializes one indirect PDF object directly into `out` in a single pass,
/// without cloning the object or building a temporary document. Stream objects
/// always emit a direct `/Length` matching `stream.content.len()`.
pub(crate) fn write_indirect_object(
    out: &mut impl Write,
    id: ObjectId,
    object: &Object,
) -> Result<()> {
    write_indirect_object_inner(out, id, object, None)
}

/// Like `write_indirect_object`, preserving original source spellings for
/// unchanged real numbers in reserialized dictionaries.
pub(crate) fn write_indirect_object_with_spelling<'a>(
    out: &mut impl Write,
    id: ObjectId,
    object: &Object,
    spelling: impl Fn(&[u8], f32) -> Option<&'a str>,
) -> Result<()> {
    let mut path = Vec::new();
    let mut lookup = SpellingLookup {
        path: &mut path,
        lookup: &spelling,
    };
    write_indirect_object_inner(out, id, object, Some(&mut lookup))
}

fn write_indirect_object_inner(
    out: &mut impl Write,
    id: ObjectId,
    object: &Object,
    spelling: Option<&mut SpellingLookup<'_, '_>>,
) -> Result<()> {
    writeln!(out, "{} {} obj", id.0, id.1)?;
    if let Object::Stream(stream) = object {
        write_stream_dictionary(
            out,
            &stream.dict,
            i64::try_from(stream.content.len())?,
            spelling,
        )?;
        out.write_all(b"stream\n")?;
        out.write_all(&stream.content)?;
        out.write_all(b"\nendstream")?;
    } else {
        write_object(out, object, spelling)?;
    }
    out.write_all(b"\nendobj\n")?;
    Ok(())
}

/// Serializes a direct PDF dictionary (such as a classic trailer) into `out`.
pub(crate) fn write_direct_dictionary(out: &mut impl Write, dictionary: &Dictionary) -> Result<()> {
    write_dictionary(out, dictionary, None)
}

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn need_separator(object: &Object) -> bool {
    matches!(
        object,
        Object::Null
            | Object::Boolean(_)
            | Object::Integer(_)
            | Object::Real(_)
            | Object::Reference(_)
    )
}

/// Optional source-spelling lookup for preserving original real-number tokens.
struct SpellingLookup<'r, 's> {
    path: &'r mut Vec<u8>,
    lookup: &'r dyn Fn(&[u8], f32) -> Option<&'s str>,
}

fn write_object(
    out: &mut impl Write,
    object: &Object,
    mut spelling: Option<&mut SpellingLookup<'_, '_>>,
) -> Result<()> {
    match object {
        Object::Null => out.write_all(b"null")?,
        Object::Boolean(value) => out.write_all(if *value { b"true" } else { b"false" })?,
        Object::Integer(value) => write!(out, "{value}")?,
        Object::Real(value) => match spelling
            .as_deref()
            .and_then(|lookup| (lookup.lookup)(lookup.path, *value))
        {
            Some(text) => out.write_all(text.as_bytes())?,
            None => write!(out, "{value}")?,
        },
        Object::Name(name) => write_name(out, name)?,
        Object::String(text, StringFormat::Literal) => write_literal_string(out, text)?,
        Object::String(text, StringFormat::Hexadecimal) => {
            out.write_all(b"<")?;
            for &byte in text {
                out.write_all(&[
                    HEX_UPPER[(byte >> 4) as usize],
                    HEX_UPPER[(byte & 0x0F) as usize],
                ])?;
            }
            out.write_all(b">")?;
        }
        Object::Array(items) => {
            out.write_all(b"[")?;
            for (index, item) in items.iter().enumerate() {
                if index > 0 && need_separator(item) {
                    out.write_all(b" ")?;
                }
                if let Some(lookup) = spelling.as_deref_mut() {
                    let mark = lookup.path.len();
                    path_index(lookup.path, index);
                    write_object(out, item, Some(lookup))?;
                    lookup.path.truncate(mark);
                } else {
                    write_object(out, item, None)?;
                }
            }
            out.write_all(b"]")?;
        }
        Object::Dictionary(dictionary) => write_dictionary(out, dictionary, spelling)?,
        Object::Stream(_) => return Err("A stream cannot be written as a direct object".into()),
        Object::Reference(id) => write!(out, "{} {} R", id.0, id.1)?,
    }
    Ok(())
}

fn write_dictionary(
    out: &mut impl Write,
    dictionary: &Dictionary,
    mut spelling: Option<&mut SpellingLookup<'_, '_>>,
) -> Result<()> {
    out.write_all(b"<<")?;
    for (key, value) in dictionary.iter() {
        write_name(out, key)?;
        if need_separator(value) {
            out.write_all(b" ")?;
        }
        if let Some(lookup) = spelling.as_deref_mut() {
            let mark = lookup.path.len();
            path_key(lookup.path, key);
            write_object(out, value, Some(lookup))?;
            lookup.path.truncate(mark);
        } else {
            write_object(out, value, None)?;
        }
    }
    out.write_all(b">>")?;
    Ok(())
}

/// Writes a stream dictionary with a direct `/Length` equal to `length`
/// without cloning the dictionary.
fn write_stream_dictionary(
    out: &mut impl Write,
    dictionary: &Dictionary,
    length: i64,
    mut spelling: Option<&mut SpellingLookup<'_, '_>>,
) -> Result<()> {
    out.write_all(b"<<")?;
    let mut wrote_length = false;
    for (key, value) in dictionary.iter() {
        write_name(out, key)?;
        if key.as_slice() == b"Length" {
            wrote_length = true;
            write!(out, " {length}")?;
            continue;
        }
        if need_separator(value) {
            out.write_all(b" ")?;
        }
        if let Some(lookup) = spelling.as_deref_mut() {
            let mark = lookup.path.len();
            path_key(lookup.path, key);
            write_object(out, value, Some(lookup))?;
            lookup.path.truncate(mark);
        } else {
            write_object(out, value, None)?;
        }
    }
    if !wrote_length {
        write!(out, "/Length {length}")?;
    }
    out.write_all(b">>")?;
    Ok(())
}

fn write_name(out: &mut impl Write, name: &[u8]) -> std::io::Result<()> {
    out.write_all(b"/")?;
    for &byte in name {
        if b" \t\n\r\x0C()<>[]{}/%#".contains(&byte) || !(33..=126).contains(&byte) {
            out.write_all(&[
                b'#',
                HEX_UPPER[(byte >> 4) as usize],
                HEX_UPPER[(byte & 0x0F) as usize],
            ])?;
        } else {
            out.write_all(&[byte])?;
        }
    }
    Ok(())
}

/// lopdf's literal form: backslashes, carriage returns and unbalanced
/// parentheses are escaped.
fn write_literal_string(out: &mut impl Write, text: &[u8]) -> std::io::Result<()> {
    if !text
        .iter()
        .any(|byte| matches!(byte, b'(' | b')' | b'\\' | b'\r'))
    {
        out.write_all(b"(")?;
        out.write_all(text)?;
        return out.write_all(b")");
    }
    let mut escaped = vec![false; text.len()];
    let mut open = Vec::new();
    for (index, byte) in text.iter().enumerate() {
        match byte {
            b'(' => open.push(index),
            b')' => {
                if open.pop().is_none() {
                    escaped[index] = true;
                }
            }
            b'\\' | b'\r' => escaped[index] = true,
            _ => {}
        }
    }
    for index in open {
        escaped[index] = true;
    }
    out.write_all(b"(")?;
    for (byte, escape) in text.iter().zip(escaped) {
        if escape {
            out.write_all(b"\\")?;
            out.write_all(&[if *byte == b'\r' { b'r' } else { *byte }])?;
        } else {
            out.write_all(&[*byte])?;
        }
    }
    out.write_all(b")")
}
