//! Save As only. A recovered parse, a partial graph or a changed stream cannot
//! establish that the smaller file can replace the working revision.
use super::*;
use crate::{lookup_real_spelling, open_append_base_index, path_index, path_key};
use evb_pdf_reader::pdf_source::decimal;

const MAX_TRAILER_WINDOW_BYTES: u64 = 4 * 1024 * 1024;
const MAX_VERIFY_DEPTH: usize = 256;
const STREAM_COMPARE_CHUNK_BYTES: usize = 64 * 1024;

fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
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

/// The reader projects the standard trailer keys. Read the complete dictionary
/// as well so a private value or an object reachable only through it cannot vanish.
/// Decline long or ambiguous cross-reference headers instead of searching arbitrary
/// trailing data for something that looks like another trailer.
fn extract_raw_terminal_trailer_dict_bytes<S: ByteSource>(
    source: &S,
    len: u64,
    xref_start: u64,
) -> Result<(Vec<u8>, bool)> {
    let length = len
        .checked_sub(xref_start)
        .ok_or("Invalid cross-reference offset")?;
    let mut head = vec![0; length.min(MAX_TRAILER_WINDOW_BYTES) as usize];
    source
        .read_at(xref_start, &mut head)
        .map_err(io_domain_error)?;
    let start = head
        .windows(2)
        .position(|w| w == b"<<")
        .ok_or("Missing trailer dictionary")?;
    let prefix = std::str::from_utf8(&head[..start])?.trim_ascii();
    // There must be no comment or other dictionary before this one.
    let stream = if let Some(table) = prefix.strip_prefix("xref") {
        let rows = table.strip_suffix("trailer").ok_or("Missing trailer")?;
        if !rows
            .bytes()
            .all(|b| b.is_ascii_digit() || is_pdf_whitespace(b) || matches!(b, b'f' | b'n'))
        {
            return Err("Ambiguous cross-reference table".into());
        }
        false
    } else {
        let mut header = prefix.split_ascii_whitespace();
        for _ in 0..2 {
            header
                .next()
                .ok_or("Missing object number")?
                .parse::<u32>()?;
        }
        if header.next() != Some("obj") || header.next().is_some() {
            return Err("Ambiguous cross-reference stream".into());
        }
        true
    };
    let end = scan_pdf_dict_end(&head, start).ok_or("Incomplete trailer dictionary")?;
    let rest = &head[skip_pdf_ws_and_comments(&head, end)..];
    if stream {
        if !rest.starts_with(b"stream") {
            return Err("Missing cross-reference stream".into());
        }
    } else {
        let tail = std::str::from_utf8(rest)?.trim_ascii();
        let offset = tail
            .strip_prefix("startxref")
            .and_then(|s| s.trim_ascii().strip_suffix("%%EOF"));
        if length > MAX_TRAILER_WINDOW_BYTES
            || offset.and_then(|s| s.trim_ascii().parse().ok()) != Some(xref_start)
        {
            return Err("Ambiguous terminal trailer".into());
        }
    }
    Ok((head[start..end].to_vec(), stream))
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

struct StrictSingleSectionPdf<'a, S: ByteSource> {
    pdf: SourcePdf<&'a RangeCacheSource<&'a S>>,
    pages: Vec<ObjectId>,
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
    if raw_trailer.has(b"Encrypt") {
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
        trailer_reals,
    })
}

pub(super) fn rewrite<S: ByteSource>(
    inputs: &[(S, u64)],
    output: &mut impl Write,
) -> Result<Report> {
    if inputs.len() != 1 {
        return Err("Expected one PDF input".into());
    }
    let (source, len) = &inputs[0];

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

/// Compare from the trailer outwards. Only stream lengths may switch
/// between a direct number and a reference, after checking the actual bytes.
struct Comparison<'a> {
    spellings: (&'a Reals, &'a Reals),
    id: ObjectId,
    pending: &'a mut Vec<ObjectId>,
    path: Vec<u8>,
}

impl Comparison<'_> {
    fn dictionary(
        &mut self,
        a: &Dictionary,
        b: &Dictionary,
        stream: bool,
        depth: usize,
    ) -> Result<bool> {
        if a.len() != b.len() {
            return Ok(false);
        }
        for (key, left) in a.iter() {
            if stream && key == b"Length" {
                continue;
            }
            let Ok(right) = b.get(key) else {
                return Ok(false);
            };
            let mark = self.path.len();
            path_key(&mut self.path, key);
            if !self.same(left, right, depth + 1)? {
                return Ok(false);
            }
            self.path.truncate(mark);
        }
        Ok(true)
    }

    fn same(&mut self, a: &Object, b: &Object, depth: usize) -> Result<bool> {
        if depth > MAX_VERIFY_DEPTH {
            return Err("Verification depth limit".into());
        }
        Ok(match (a, b) {
            (Object::Null, Object::Null) => true,
            (Object::Boolean(x), Object::Boolean(y)) => x == y,
            (Object::Integer(x), Object::Integer(y)) => x == y,
            (Object::Real(x), _) if x.is_finite() => {
                let left = real_spelling_string(self.spellings.0, self.id, &self.path, *x);
                let right = match b {
                    Object::Real(y) if y.is_finite() && x == y => {
                        real_spelling_string(self.spellings.1, self.id, &self.path, *y)
                    }
                    Object::Integer(y) => y.to_string(),
                    _ => return Ok(false),
                };
                decimal(&left) == decimal(&right)
            }
            (Object::Name(x), Object::Name(y)) => x == y,
            (Object::String(x, _), Object::String(y, _)) => x == y,
            (Object::Reference(x), Object::Reference(y)) if x == y => {
                self.pending.push(*x);
                true
            }
            (Object::Array(xs), Object::Array(ys)) if xs.len() == ys.len() => {
                for (index, (x, y)) in xs.iter().zip(ys).enumerate() {
                    let mark = self.path.len();
                    path_index(&mut self.path, index);
                    if !self.same(x, y, depth + 1)? {
                        return Ok(false);
                    }
                    self.path.truncate(mark);
                }
                true
            }
            (Object::Dictionary(x), Object::Dictionary(y)) => {
                self.dictionary(x, y, false, depth)?
            }
            _ => false,
        })
    }
}

pub(super) fn verify<S: ByteSource>(inputs: &[(S, u64)]) -> Result<Report> {
    let [(source, len), (other, size)] = inputs else {
        return Err("Expected original and smaller PDF".into());
    };
    let source_cache = RangeCacheSource::new(source);
    let other_cache = RangeCacheSource::new(other);
    let a = open_strict_single_section(&source_cache, *len)?;
    let b = open_strict_single_section(&other_cache, *size)?;
    let mut pending = Vec::new();
    let mut trailer = Comparison {
        spellings: (&a.trailer_reals, &b.trailer_reals),
        id: (1, 0),
        pending: &mut pending,
        path: Vec::new(),
    };
    if a.pages != b.pages
        || !trailer.dictionary(&a.pdf.document.trailer, &b.pdf.document.trailer, false, 0)?
    {
        return Err("Page tree or trailer differs".into());
    }
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        if seen.len() > MAX_PDF_OBJECTS {
            return Err("Verification object limit".into());
        }
        let mut comparison = Comparison {
            spellings: (a.pdf.reals(), b.pdf.reals()),
            id,
            pending: &mut pending,
            path: Vec::new(),
        };
        let same = match (
            a.pdf.document.objects.get(&id),
            b.pdf.document.objects.get(&id),
        ) {
            (Some(Object::Stream(x)), Some(Object::Stream(y))) => {
                let left = stream_slice(&a.pdf, source, id, x);
                let right = stream_slice(&b.pdf, other, id, y);
                resolved_stream_length(&a.pdf.document, x)? == left.len()
                    && resolved_stream_length(&b.pdf.document, y)? == right.len()
                    && comparison.dictionary(&x.dict, &y.dict, true, 0)?
                    && streams_bytes_equal(&left, &right)?
            }
            (Some(x), Some(y)) => comparison.same(x, y, 0)?,
            _ => false,
        };
        if !same {
            return Err(format!("Object {} {} R differs", id.0, id.1).into());
        }
    }
    Ok(Report {
        page_count: u32::try_from(a.pages.len())?,
        warnings: Vec::new(),
        pages_missing: false,
    })
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
