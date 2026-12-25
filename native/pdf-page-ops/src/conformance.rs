use super::*;
use serde::Serialize;

const PDF_REFERENCE_LIMIT: usize = 128;
const MAX_ACROFORM_FIELD_DEPTH: usize = 10;
const MAX_ACROFORM_FIELD_NODES: usize = 4096;
pub(crate) const PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Explicit encoded and decoded byte cap for catalog `/Metadata` XMP parsing.
pub(crate) const MAX_CONFORMANCE_METADATA_BYTES: usize = 2 * 1024 * 1024;
const MAX_XMP_XML_DEPTH: usize = 256;
const XML_NS_URI: &str = "http://www.w3.org/XML/1998/namespace";
const RDF_NS_URI: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const PDFA_ID_NS_URI: &str = "http://www.aiim.org/pdfa/ns/id/";
/// Upper bound for a single `<pdfaid:part>` or `<pdfaid:conformance>` token so
/// malformed/oversized XMP claims never grow WASM memory or exceed the 64 KiB
/// native conformance JSON response cap.
pub(crate) const MAX_PDFA_MARKER_TOKEN_BYTES: usize = 256;
const PDFA_PART_OPEN_TAG: &[u8] = b"<pdfaid:part>";
const PDFA_PART_CLOSE_TAG: &[u8] = b"</pdfaid:part>";
const PDFA_CONFORMANCE_OPEN_TAG: &[u8] = b"<pdfaid:conformance>";
const PDFA_CONFORMANCE_CLOSE_TAG: &[u8] = b"</pdfaid:conformance>";
const PDF_ENCRYPT_MARKER: &[u8] = b"/Encrypt";

/// WHATWG `TextDecoder('latin1')` (Windows-1252) mapping for bytes `0x80..=0x9F`.
const WINDOWS_1252_80_9F: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PdfaMetadataReason {
    Present,
    Absent,
    NoClaim,
    TooLarge,
    Malformed,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PdfConformanceFacts {
    pub(crate) is_signed: bool,
    /// A signature field is filled with something that cannot be read, so without another signature
    /// `is_signed` is not a proof that there is none. Only told where it is so.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) has_unreadable_signature: bool,
    /// A signature field names an object that is null or not in the file. The field is empty, unless this is a
    /// copy made of a damaged file, which can have lost the signature. Only told where it is so.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) has_missing_signature: bool,
    pub(crate) is_encrypted: bool,
    pub(crate) is_tagged: bool,
    pub(crate) has_acro_form: bool,
    /// Whether `/AcroForm` has non-document-signature interactive fields
    /// (matching PDF.js `formInfo.hasAcroForm`); `None` when the field graph
    /// is malformed or exceeds traversal bounds.
    pub(crate) has_acro_form_fields: Option<bool>,
    pub(crate) has_xfa: bool,
    /// Catalog `/NeedsRendering`: an XFA notice hint, never a save restriction.
    pub(crate) needs_rendering: Option<bool>,
    pub(crate) pdfa_level: Option<String>,
    pub(crate) pdfa_metadata_reason: PdfaMetadataReason,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PdfMarkerEvidence {
    pub(crate) is_encrypted: bool,
    pub(crate) pdfa_level: Option<String>,
}

/// Matches JS `/\s/u` over WHATWG `latin1` (Windows-1252) decoded bytes (`0x00..=0xFF`).
#[inline]
fn is_latin1_js_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r' | 0xA0)
}

/// Matches JS `/\w/u` over WHATWG `latin1` (Windows-1252) decoded bytes (`0x00..=0xFF`).
#[inline]
fn is_latin1_js_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

#[inline]
fn decode_windows_1252_byte(byte: u8) -> char {
    if (0x80..=0x9F).contains(&byte) {
        WINDOWS_1252_80_9F[(byte - 0x80) as usize]
    } else {
        char::from(byte)
    }
}

fn decode_latin1_token(bytes: &[u8], uppercase: bool) -> String {
    if uppercase {
        let mut out = String::with_capacity(bytes.len());
        for &byte in bytes {
            for ch in decode_windows_1252_byte(byte).to_uppercase() {
                out.push(ch);
            }
        }
        out
    } else {
        bytes
            .iter()
            .map(|&byte| decode_windows_1252_byte(byte))
            .collect()
    }
}

/// Exact streaming state machine for `/Encrypt\b` across arbitrary chunk boundaries.
struct EncryptMarkerScanner {
    matched: usize,
    found: bool,
}

impl EncryptMarkerScanner {
    fn new(already_encrypted: bool) -> Self {
        Self {
            matched: 0,
            found: already_encrypted,
        }
    }

    #[inline]
    fn is_idle(&self) -> bool {
        self.found || self.matched == 0
    }

    #[inline]
    fn feed_byte(&mut self, byte: u8) {
        if self.found {
            return;
        }
        if self.matched == 0 {
            if byte == b'/' {
                self.matched = 1;
            }
            return;
        }
        if self.matched == PDF_ENCRYPT_MARKER.len() {
            if !is_latin1_js_word(byte) {
                self.found = true;
                return;
            }
            self.matched = usize::from(byte == b'/');
        } else if byte == PDF_ENCRYPT_MARKER[self.matched] {
            self.matched += 1;
        } else {
            self.matched = usize::from(byte == b'/');
        }
    }

    fn finish(&mut self) {
        if !self.found && self.matched == PDF_ENCRYPT_MARKER.len() {
            self.found = true;
        }
    }
}

#[derive(Clone, Copy)]
enum XmlTagScanState {
    SeekOpen(usize),
    SkipLeadingWs,
    ReadToken,
    SkipTrailingWs,
    MatchClose(usize),
}

/// Exact streaming state machine for `<tag>\s*([^<\s]{1,256})\s*</tag>` (case-insensitive
/// tag names) across arbitrary chunk boundaries and arbitrary whitespace lengths.
struct XmlTagTokenScanner {
    open_tag: &'static [u8],
    close_tag: &'static [u8],
    uppercase: bool,
    state: XmlTagScanState,
    token_buf: Vec<u8>,
    found: Option<String>,
}

impl XmlTagTokenScanner {
    fn new(open_tag: &'static [u8], close_tag: &'static [u8], uppercase: bool) -> Self {
        Self {
            open_tag,
            close_tag,
            uppercase,
            state: XmlTagScanState::SeekOpen(0),
            token_buf: Vec::new(),
            found: None,
        }
    }

    #[inline]
    fn is_idle(&self) -> bool {
        self.found.is_some() || matches!(self.state, XmlTagScanState::SeekOpen(0))
    }

    #[inline]
    fn feed_byte(&mut self, byte: u8) {
        if self.found.is_some() {
            return;
        }
        match self.state {
            XmlTagScanState::SeekOpen(0) => {
                if byte == b'<' {
                    self.state = XmlTagScanState::SeekOpen(1);
                }
            }
            XmlTagScanState::SeekOpen(matched) => {
                if byte.eq_ignore_ascii_case(&self.open_tag[matched]) {
                    let next = matched + 1;
                    if next == self.open_tag.len() {
                        self.token_buf.clear();
                        self.state = XmlTagScanState::SkipLeadingWs;
                    } else {
                        self.state = XmlTagScanState::SeekOpen(next);
                    }
                } else {
                    self.state = XmlTagScanState::SeekOpen(usize::from(byte == b'<'));
                }
            }
            XmlTagScanState::SkipLeadingWs => {
                if is_latin1_js_whitespace(byte) {
                    // Arbitrary whitespace length is accepted in O(1) memory.
                } else if byte == b'<' {
                    self.state = XmlTagScanState::SeekOpen(1);
                } else {
                    self.token_buf.clear();
                    self.token_buf.push(byte);
                    self.state = XmlTagScanState::ReadToken;
                }
            }
            XmlTagScanState::ReadToken => {
                if byte == b'<' {
                    self.state = XmlTagScanState::MatchClose(1);
                } else if is_latin1_js_whitespace(byte) {
                    self.state = XmlTagScanState::SkipTrailingWs;
                } else if self.token_buf.len() < MAX_PDFA_MARKER_TOKEN_BYTES {
                    self.token_buf.push(byte);
                } else {
                    // Oversized token: discard candidate so malformed XMP never
                    // blows past bounded memory or the 64 KiB stdout response cap.
                    self.token_buf.clear();
                    self.state = XmlTagScanState::SeekOpen(0);
                }
            }
            XmlTagScanState::SkipTrailingWs => {
                if is_latin1_js_whitespace(byte) {
                    // Arbitrary trailing whitespace is accepted in O(1) memory.
                } else if byte == b'<' {
                    self.state = XmlTagScanState::MatchClose(1);
                } else {
                    self.token_buf.clear();
                    self.state = XmlTagScanState::SeekOpen(0);
                }
            }
            XmlTagScanState::MatchClose(matched) => {
                if byte.eq_ignore_ascii_case(&self.close_tag[matched]) {
                    let next = matched + 1;
                    if next == self.close_tag.len() {
                        self.found = Some(decode_latin1_token(&self.token_buf, self.uppercase));
                        self.token_buf.clear();
                        return;
                    }
                    self.state = XmlTagScanState::MatchClose(next);
                } else if matched == 1 && byte.eq_ignore_ascii_case(&self.open_tag[1]) {
                    // Handles nested `<pdfaid:part>foo<pdfaid:part>2</pdfaid:part>`
                    // and `<pdfaid:part>foo <pdfaid:part>2</pdfaid:part>`.
                    self.token_buf.clear();
                    self.state = XmlTagScanState::SeekOpen(2);
                } else {
                    self.token_buf.clear();
                    self.state = XmlTagScanState::SeekOpen(usize::from(byte == b'<'));
                }
            }
        }
    }
}

/// Finds the first byte in `slice` that could start a remaining marker (`/E` or `<p`/`<P`)
/// in a single vectorized pass (64 bytes/iter via wasm32 `simd128`, 8 bytes/iter SWAR elsewhere).
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn find_next_marker_trigger(slice: &[u8], seek_slash: bool, seek_lt: bool) -> Option<usize> {
    use core::arch::wasm32::{
        u8x16_bitmask, u8x16_eq, u8x16_splat, v128, v128_and, v128_any_true, v128_load, v128_or,
    };

    if !seek_slash && !seek_lt {
        return None;
    }

    let len = slice.len();
    let ptr = slice.as_ptr();
    let slash = u8x16_splat(b'/');
    let cap_e = u8x16_splat(b'E');
    let lt = u8x16_splat(b'<');
    let lower_p = u8x16_splat(b'p');
    let ascii_case_bit = u8x16_splat(0x20);
    let mut i = 0;

    // Match 2-byte prefixes ("/E" for /Encrypt, "<p"/"<P" for <pdfaid:*) so
    // PDFs packed with hex strings (<0041>) or PDF names (/Type) do not stall
    // the scanner on every '<' or '/'.
    let match_pair = |v0: v128, v1: v128| -> v128 {
        if seek_slash && seek_lt {
            let slash_hit = v128_and(u8x16_eq(v0, slash), u8x16_eq(v1, cap_e));
            let lt_hit = v128_and(
                u8x16_eq(v0, lt),
                u8x16_eq(v128_or(v1, ascii_case_bit), lower_p),
            );
            v128_or(slash_hit, lt_hit)
        } else if seek_slash {
            v128_and(u8x16_eq(v0, slash), u8x16_eq(v1, cap_e))
        } else {
            v128_and(
                u8x16_eq(v0, lt),
                u8x16_eq(v128_or(v1, ascii_case_bit), lower_p),
            )
        }
    };

    // Unrolled 64-byte fast path (requires i + 65 <= len for the +1 lookahead load).
    while i + 65 <= len {
        // SAFETY: `i + 65 <= len` ensures all loads at offsets `i..i+65` stay in bounds.
        let (h0, h1, h2, h3) = unsafe {
            (
                match_pair(
                    v128_load(ptr.add(i).cast::<v128>()),
                    v128_load(ptr.add(i + 1).cast::<v128>()),
                ),
                match_pair(
                    v128_load(ptr.add(i + 16).cast::<v128>()),
                    v128_load(ptr.add(i + 17).cast::<v128>()),
                ),
                match_pair(
                    v128_load(ptr.add(i + 32).cast::<v128>()),
                    v128_load(ptr.add(i + 33).cast::<v128>()),
                ),
                match_pair(
                    v128_load(ptr.add(i + 48).cast::<v128>()),
                    v128_load(ptr.add(i + 49).cast::<v128>()),
                ),
            )
        };
        let combined = v128_or(v128_or(h0, h1), v128_or(h2, h3));
        if v128_any_true(combined) {
            let m0 = u8x16_bitmask(h0);
            if m0 != 0 {
                return Some(i + m0.trailing_zeros() as usize);
            }
            let m1 = u8x16_bitmask(h1);
            if m1 != 0 {
                return Some(i + 16 + m1.trailing_zeros() as usize);
            }
            let m2 = u8x16_bitmask(h2);
            if m2 != 0 {
                return Some(i + 32 + m2.trailing_zeros() as usize);
            }
            let m3 = u8x16_bitmask(h3);
            return Some(i + 48 + m3.trailing_zeros() as usize);
        }
        i += 64;
    }

    while i + 17 <= len {
        // SAFETY: `i + 17 <= len` ensures both 16-byte loads at `i` and `i + 1` stay in bounds.
        let h = unsafe {
            match_pair(
                v128_load(ptr.add(i).cast::<v128>()),
                v128_load(ptr.add(i + 1).cast::<v128>()),
            )
        };
        let mask = u8x16_bitmask(h);
        if mask != 0 {
            return Some(i + mask.trailing_zeros() as usize);
        }
        i += 16;
    }

    // Scalar tail: treat a trailing '/' or '<' at the very end of the chunk
    // as a trigger so chunk-boundary splits transition the scanner cleanly.
    while i < len {
        let byte = slice[i];
        let next = slice.get(i + 1).copied();
        if (seek_slash && byte == b'/' && next.is_none_or(|b| b == b'E'))
            || (seek_lt && byte == b'<' && next.is_none_or(|b| (b | 0x20) == b'p'))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline]
fn find_next_marker_trigger(slice: &[u8], seek_slash: bool, seek_lt: bool) -> Option<usize> {
    if !seek_slash && !seek_lt {
        return None;
    }
    const LO_BITS: u64 = 0x0101_0101_0101_0101;
    const HI_BITS: u64 = 0x8080_8080_8080_8080;
    const SLASH_MASK: u64 = LO_BITS * (b'/' as u64);
    const CAP_E_MASK: u64 = LO_BITS * (b'E' as u64);
    const LT_MASK: u64 = LO_BITS * (b'<' as u64);
    const LOWER_P_MASK: u64 = LO_BITS * (b'p' as u64);
    const CASE_BIT_MASK: u64 = LO_BITS * 0x20;

    #[inline]
    fn zero_byte_lanes(word: u64) -> u64 {
        word.wrapping_sub(LO_BITS) & !word & HI_BITS
    }

    let len = slice.len();
    let mut i = 0;
    while i + 9 <= len {
        let w0 = u64::from_ne_bytes([
            slice[i],
            slice[i + 1],
            slice[i + 2],
            slice[i + 3],
            slice[i + 4],
            slice[i + 5],
            slice[i + 6],
            slice[i + 7],
        ]);
        let w1 = u64::from_ne_bytes([
            slice[i + 1],
            slice[i + 2],
            slice[i + 3],
            slice[i + 4],
            slice[i + 5],
            slice[i + 6],
            slice[i + 7],
            slice[i + 8],
        ]);
        let slash_hit = if seek_slash {
            zero_byte_lanes(w0 ^ SLASH_MASK) & zero_byte_lanes(w1 ^ CAP_E_MASK)
        } else {
            0
        };
        let lt_hit = if seek_lt {
            zero_byte_lanes(w0 ^ LT_MASK) & zero_byte_lanes((w1 | CASE_BIT_MASK) ^ LOWER_P_MASK)
        } else {
            0
        };
        if (slash_hit | lt_hit) != 0 {
            for j in 0..8 {
                let byte = slice[i + j];
                let next = slice[i + j + 1];
                if (seek_slash && byte == b'/' && next == b'E')
                    || (seek_lt && byte == b'<' && (next | 0x20) == b'p')
                {
                    return Some(i + j);
                }
            }
        }
        i += 8;
    }
    while i < len {
        let byte = slice[i];
        let next = slice.get(i + 1).copied();
        if (seek_slash && byte == b'/' && next.is_none_or(|b| b == b'E'))
            || (seek_lt && byte == b'<' && next.is_none_or(|b| (b | 0x20) == b'p'))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn scan_chunk_single_pass(
    slice: &[u8],
    encrypt: &mut EncryptMarkerScanner,
    part: &mut XmlTagTokenScanner,
    conformance: &mut XmlTagTokenScanner,
) {
    let mut i = 0;
    while i < slice.len() {
        if encrypt.found && part.found.is_some() && conformance.found.is_some() {
            return;
        }
        if encrypt.is_idle() && part.is_idle() && conformance.is_idle() {
            let seek_slash = !encrypt.found;
            let seek_lt = part.found.is_none() || conformance.found.is_none();
            let Some(rel) = find_next_marker_trigger(&slice[i..], seek_slash, seek_lt) else {
                return;
            };
            i += rel;
        }
        let byte = slice[i];
        i += 1;
        encrypt.feed_byte(byte);
        part.feed_byte(byte);
        conformance.feed_byte(byte);
    }
}

/// Streams raw PDF bytes in bounded chunks to detect `/Encrypt\b` and XMP PDF/A
/// markers (`<pdfaid:part>` / `<pdfaid:conformance>`), short-circuiting as soon
/// as both encryption and full PDF/A part+conformance are definitively determined.
pub(crate) fn scan_pdf_marker_evidence<S: ByteSource>(
    bytes: &S,
    len: u64,
    already_encrypted: bool,
) -> Result<PdfMarkerEvidence> {
    scan_pdf_marker_evidence_with_chunk_size(
        bytes,
        len,
        already_encrypted,
        PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES,
    )
}

fn scan_pdf_marker_evidence_with_chunk_size<S: ByteSource>(
    bytes: &S,
    len: u64,
    already_encrypted: bool,
    chunk_bytes: usize,
) -> Result<PdfMarkerEvidence> {
    if len == 0 {
        return Ok(PdfMarkerEvidence {
            is_encrypted: already_encrypted,
            pdfa_level: None,
        });
    }

    let mut encrypt = EncryptMarkerScanner::new(already_encrypted);
    let mut part = XmlTagTokenScanner::new(PDFA_PART_OPEN_TAG, PDFA_PART_CLOSE_TAG, false);
    let mut conformance =
        XmlTagTokenScanner::new(PDFA_CONFORMANCE_OPEN_TAG, PDFA_CONFORMANCE_CLOSE_TAG, true);

    let chunk_size = chunk_bytes.max(1);
    let buf_len = len.min(chunk_size as u64) as usize;
    let mut buf = vec![0u8; buf_len];
    let mut offset: u64 = 0;

    while offset < len {
        let to_read = (len - offset).min(chunk_size as u64) as usize;
        let slice = &mut buf[..to_read];
        bytes.read_at(offset, slice).map_err(io_domain_error)?;
        offset += to_read as u64;

        scan_chunk_single_pass(slice, &mut encrypt, &mut part, &mut conformance);

        if encrypt.found && part.found.is_some() && conformance.found.is_some() {
            break;
        }
    }

    if offset >= len {
        encrypt.finish();
    }

    let pdfa_level = part.found.map(|part_value| {
        let conformance_value = conformance.found.unwrap_or_default();
        format!("PDF/A-{part_value}{conformance_value}")
    });

    Ok(PdfMarkerEvidence {
        is_encrypted: encrypt.found,
        pdfa_level,
    })
}

fn resolve_reference_with_id<'a>(
    document: &'a Document,
    object: &'a Object,
) -> Result<Option<(Option<ObjectId>, &'a Object)>> {
    let mut current = object;
    let mut terminal_id = None;
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(object_id) = current.as_reference() else {
            return Ok(Some((terminal_id, current)));
        };
        terminal_id = Some(object_id);
        match document.get_object(object_id) {
            Ok(next) => current = next,
            Err(lopdf::Error::ObjectNotFound(_)) => return Ok(None),
            Err(error) => {
                return Err(format!("Failed to resolve PDF object {object_id:?}: {error}").into())
            }
        }
    }
    Err("PDF reference chain exceeded the conformance dereference limit".into())
}

fn resolved_object<'a>(document: &'a Document, object: &'a Object) -> Result<&'a Object> {
    let mut current = object;
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(object_id) = current.as_reference() else {
            return Ok(current);
        };
        current = document
            .get_object(object_id)
            .map_err(|error| format!("Failed to resolve PDF object {object_id:?}: {error}"))?;
    }
    Err("PDF reference chain exceeded the conformance dereference limit".into())
}

fn dictionary_is_signature(document: &Document, dictionary: &Dictionary) -> bool {
    let is_signature_dictionary = |candidate: &Dictionary| {
        candidate
            .get(b"Type")
            .ok()
            .and_then(|value| value.as_name().ok())
            .is_some_and(|value| value == b"Sig")
            || (candidate.has(b"ByteRange") && candidate.has(b"Contents"))
    };
    is_signature_dictionary(dictionary)
        || dictionary
            .get(b"V")
            .ok()
            .and_then(|value| resolved_object(document, value).ok())
            .and_then(|value| value.as_dict().ok())
            .is_some_and(is_signature_dictionary)
}

/// What a signature field holds that has no signature the check knows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LeftSignature {
    /// `/V` names an object that is null or not in the file. By the PDF rules the field is empty.
    Missing,
    /// `/V` leads in a circle, to something that is no signature, or to an object that the index lists and
    /// that could not be read. Where the index had to be rebuilt, a missing object can be a signature that
    /// was lost.
    Unreadable,
}

fn left_signature(document: &Document, dictionary: &Dictionary) -> Option<LeftSignature> {
    let value = dictionary.get(b"V").ok()?;
    if matches!(value, Object::Null)
        || dictionary_is_signature(document, dictionary)
        || !is_signature_field(document, dictionary)
    {
        return None;
    }
    let missing = if document.xref_recovery.is_some() {
        LeftSignature::Unreadable
    } else {
        LeftSignature::Missing
    };
    let mut current = value;
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(id) = current.as_reference() else {
            break;
        };
        match document.objects.get(&id) {
            Some(Object::Null) => return Some(missing),
            Some(object) => current = object,
            None if crate::structure::is_in_use(document, id) => break,
            None => return Some(missing),
        }
    }
    Some(LeftSignature::Unreadable)
}

fn left_signatures(document: &Document) -> Vec<LeftSignature> {
    document
        .objects
        .values()
        .filter_map(|object| left_signature(document, object.as_dict().ok()?))
        .collect()
}

/// The indexed reader gives null for a member that its object stream does not hold, although the index lists
/// it. Only then, which is rare, the whole file is read, which tells the two apart. A file too large for that,
/// or that cannot be read so, leaves it unknown.
fn check_missing_signatures<S: ByteSource>(
    bytes: &S,
    len: u64,
    facts: &mut PdfConformanceFacts,
) -> Result<()> {
    if !facts.has_missing_signature || facts.has_unreadable_signature {
        return Ok(());
    }
    let mut data = Vec::new();
    let is_held = usize::try_from(len).is_ok_and(|len| {
        len <= MAX_ENCODED_PDF_BYTES && {
            let is_reserved = data.try_reserve_exact(len).is_ok();
            if is_reserved {
                data.resize(len, 0);
            }
            is_reserved
        }
    });
    if is_held {
        bytes.read_at(0, &mut data).map_err(io_domain_error)?;
    }
    facts.has_unreadable_signature = !is_held
        || load_pdf_bytes_bounded(&data, None).map_or(true, |document| {
            document.xref_recovery.is_some()
                || left_signatures(&document).contains(&LeftSignature::Unreadable)
        });
    Ok(())
}

/// Whether the `/FT` of the field, its own or that of a parent, is `/Sig`.
fn is_signature_field(document: &Document, dictionary: &Dictionary) -> bool {
    let mut field = dictionary;
    for _ in 0..PDF_REFERENCE_LIMIT {
        if let Ok(kind) = field.get(b"FT") {
            return resolved_object(document, kind)
                .ok()
                .and_then(|kind| kind.as_name().ok())
                .is_some_and(|kind| kind == b"Sig");
        }
        let Some(parent) = field
            .get(b"Parent")
            .ok()
            .and_then(|parent| resolved_object(document, parent).ok())
            .and_then(|parent| parent.as_dict().ok())
        else {
            return false;
        };
        field = parent;
    }
    false
}

fn required_dictionary<'a>(
    document: &'a Document,
    value: &'a Object,
    field_name: &str,
) -> Result<&'a Dictionary> {
    if matches!(value, Object::Null) {
        return Err(format!("PDF {field_name} is missing").into());
    }
    let object = resolved_object(document, value)?;
    if matches!(object, Object::Null) {
        return Err(format!("PDF {field_name} is missing").into());
    }
    object.as_dict().map_err(|error| {
        format!("PDF conformance {field_name} is not a dictionary: {error}").into()
    })
}

/// Resolves an optional catalog dictionary (`/AcroForm`, `/StructTreeRoot`,
/// `/Perms`): missing, null, free/dangling references, and wrong-typed values
/// read as absent without discarding other conformance facts, while reference
/// cycles still propagate an error (L-48).
fn optional_dictionary<'a>(
    document: &'a Document,
    value: Option<&'a Object>,
) -> Result<Option<&'a Dictionary>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if matches!(value, Object::Null) {
        return Ok(None);
    }
    let Some((_, object)) = resolve_reference_with_id(document, value)? else {
        return Ok(None);
    };
    Ok(object.as_dict().ok())
}

fn acro_form_has_xfa(document: &Document, acro_form: Option<&Dictionary>) -> Result<bool> {
    Ok(match acro_form.and_then(|form| form.get(b"XFA").ok()) {
        None => false,
        Some(value) => resolve_reference_with_id(document, value)?
            .is_some_and(|(_, resolved)| !matches!(resolved, Object::Null)),
    })
}

/// Which XFA notice an open document needs, by the rule of Stable's
/// `resolveXfaFormNoticeKind`: `pure` when `/NeedsRendering` is true or no
/// AcroForm field is left to show, else `hybrid`.
pub(crate) fn catalog_xfa_form(document: &Document) -> Option<&'static str> {
    let catalog = document.catalog().ok()?;
    let acro_form = optional_dictionary(document, catalog.get(b"AcroForm").ok()).ok()?;
    if !acro_form_has_xfa(document, acro_form).ok()? {
        return None;
    }
    let pure = catalog_needs_rendering(document, catalog) == Some(true)
        || acro_form_has_fields(document, acro_form) == Some(false);
    Some(if pure { "pure" } else { "hybrid" })
}

/// Reads catalog `/NeedsRendering` without letting it fail the save-restriction
/// facts: an absent key is `false`, a boolean (direct or behind references) is
/// itself, and any other value, a dangling reference or a reference cycle is
/// unknown.
fn catalog_needs_rendering(document: &Document, catalog: &Dictionary) -> Option<bool> {
    let Ok(value) = catalog.get(b"NeedsRendering") else {
        return Some(false);
    };
    match resolve_reference_with_id(document, value) {
        Ok(Some((_, Object::Boolean(needs_rendering)))) => Some(*needs_rendering),
        _ => None,
    }
}

/// Missing and null entries are equivalent in a PDF dictionary. A broken
/// reference is different: it leaves the interactive form hint unknown.
fn form_entry<'a>(document: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    resolved_object(document, dict.get(key).unwrap_or(&Object::Null)).ok()
}

fn interactive_leaf<'a>(document: &'a Document, leaf: &'a Dictionary) -> Option<bool> {
    let mut field = leaf;
    for _ in 0..PDF_REFERENCE_LIMIT {
        match form_entry(document, field, b"FT")? {
            Object::Null => match form_entry(document, field, b"Parent")? {
                Object::Null => return Some(true),
                Object::Dictionary(parent) => field = parent,
                _ => return None,
            },
            Object::Name(name) if name == b"Sig" => {
                let rect = match form_entry(document, leaf, b"Rect")? {
                    Object::Null => return Some(true),
                    Object::Array(rect) if rect.len() == 4 => rect,
                    _ => return None,
                };
                let mut visible = false;
                for coordinate in rect {
                    visible |= match resolved_object(document, coordinate).ok()? {
                        Object::Integer(n) => *n != 0,
                        Object::Real(n) if n.is_finite() => *n != 0.0,
                        _ => return None,
                    };
                }
                return Some(visible);
            }
            Object::Name(_) => return Some(true),
            _ => return None,
        }
    }
    None
}

/// Bound both paths through cyclic /Kids and total visits through shared subtrees.
/// A known interactive field is decisive even when another branch is malformed.
fn interactive_fields(
    document: &Document,
    fields: &[Object],
    depth: usize,
    remaining: &mut usize,
) -> Option<bool> {
    if depth > MAX_ACROFORM_FIELD_DEPTH {
        return None;
    }
    let mut result = Some(false);
    for raw in fields {
        *remaining = remaining.checked_sub(1)?;
        let interactive = resolved_object(document, raw)
            .ok()
            .and_then(|field| field.as_dict().ok())
            .and_then(|field| match form_entry(document, field, b"Kids")? {
                Object::Null => interactive_leaf(document, field),
                Object::Array(kids) => interactive_fields(document, kids, depth + 1, remaining),
                _ => None,
            });
        match interactive {
            Some(true) => return Some(true),
            Some(false) => {}
            None => result = None,
        }
    }
    result
}

/// A form with only invisible document signatures has no interactive fields.
/// This hint controls the XFA notice independently of save restrictions.
fn acro_form_has_fields(document: &Document, acro_form: Option<&Dictionary>) -> Option<bool> {
    let Some(form) = acro_form else {
        return Some(false);
    };
    let fields = match form_entry(document, form, b"Fields")? {
        Object::Null => return Some(false),
        Object::Array(fields) if fields.is_empty() => return Some(false),
        Object::Array(fields) => fields,
        _ => return None,
    };
    match form_entry(document, form, b"SigFlags")? {
        Object::Integer(flags) if flags & 1 != 0 => {
            let mut remaining = MAX_ACROFORM_FIELD_NODES;
            interactive_fields(document, fields, 0, &mut remaining)
        }
        Object::Integer(_) | Object::Null => Some(true),
        _ => None,
    }
}

fn is_xml_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

fn is_xml_name_start(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || ch == '_'
        || ch == ':'
        || matches!(
            ch as u32,
            0xC0..=0xD6
                | 0xD8..=0xF6
                | 0xF8..=0x2FF
                | 0x370..=0x37D
                | 0x37F..=0x1FFF
                | 0x200C..=0x200D
                | 0x2070..=0x218F
                | 0x2C00..=0x2FEF
                | 0x3001..=0xD7FF
                | 0xF900..=0xFDCF
                | 0xFDF0..=0xFFFD
                | 0x10000..=0xEFFFF
        )
}

fn is_xml_name_char(ch: char) -> bool {
    is_xml_name_start(ch)
        || ch.is_ascii_digit()
        || matches!(ch, '-' | '.' | '\u{B7}')
        || matches!(ch as u32, 0x0300..=0x036F | 0x203F..=0x2040)
}

fn is_valid_xml_char(code: u32) -> Option<char> {
    if matches!(
        code,
        0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    ) {
        char::from_u32(code)
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum XmpEncoding {
    Utf8,
    Utf8Bom,
    Utf16Be,
    Utf16Le,
}

fn decode_xmp_text_with_encoding(bytes: &[u8]) -> Option<(XmpEncoding, std::borrow::Cow<'_, str>)> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(rest)
            .ok()
            .map(|text| (XmpEncoding::Utf8Bom, std::borrow::Cow::Borrowed(text)));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        if rest.len() % 2 != 0 {
            return None;
        }
        let units = rest
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]));
        let decoded = char::decode_utf16(units)
            .collect::<std::result::Result<String, _>>()
            .ok()?;
        return (decoded.len() <= MAX_CONFORMANCE_METADATA_BYTES)
            .then_some((XmpEncoding::Utf16Be, std::borrow::Cow::Owned(decoded)));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        if rest.len() % 2 != 0 {
            return None;
        }
        let units = rest
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
        let decoded = char::decode_utf16(units)
            .collect::<std::result::Result<String, _>>()
            .ok()?;
        return (decoded.len() <= MAX_CONFORMANCE_METADATA_BYTES)
            .then_some((XmpEncoding::Utf16Le, std::borrow::Cow::Owned(decoded)));
    }
    std::str::from_utf8(bytes)
        .ok()
        .map(|text| (XmpEncoding::Utf8, std::borrow::Cow::Borrowed(text)))
}

fn decode_xmp_text(bytes: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
    decode_xmp_text_with_encoding(bytes).map(|(_, text)| text)
}

fn encode_xmp_text(encoding: XmpEncoding, text: &str) -> Vec<u8> {
    match encoding {
        XmpEncoding::Utf8 => text.as_bytes().to_vec(),
        XmpEncoding::Utf8Bom => {
            let mut out = Vec::with_capacity(3 + text.len());
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            out.extend_from_slice(text.as_bytes());
            out
        }
        XmpEncoding::Utf16Be => {
            let mut out = Vec::with_capacity(2 + text.len() * 2);
            out.extend_from_slice(&[0xFE, 0xFF]);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            out
        }
        XmpEncoding::Utf16Le => {
            let mut out = Vec::with_capacity(2 + text.len() * 2);
            out.extend_from_slice(&[0xFF, 0xFE]);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
    }
}

fn decode_xml_entity(raw: &str) -> Option<char> {
    match raw {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let num = raw.strip_prefix('#')?;
            let code = if let Some(hex) = num.strip_prefix('x') {
                if hex.is_empty() || hex.len() > 8 {
                    return None;
                }
                u32::from_str_radix(hex, 16).ok()?
            } else {
                if num.is_empty() || num.len() > 10 {
                    return None;
                }
                num.parse::<u32>().ok()?
            };
            is_valid_xml_char(code)
        }
    }
}

fn split_qname(qname: &str) -> Option<(Option<&str>, &str)> {
    match qname.split_once(':') {
        None => (!qname.is_empty()).then_some((None, qname)),
        Some((prefix, local)) => {
            if prefix.is_empty() || local.is_empty() || local.contains(':') {
                None
            } else {
                Some((Some(prefix), local))
            }
        }
    }
}

fn normalize_pdfa_token(raw: &str, uppercase: bool) -> Option<String> {
    let trimmed = raw.trim_matches(is_xml_whitespace);
    if trimmed.is_empty()
        || trimmed.len() > MAX_PDFA_MARKER_TOKEN_BYTES
        || trimmed.chars().any(is_xml_whitespace)
    {
        return None;
    }
    Some(if uppercase {
        trimmed.to_uppercase()
    } else {
        trimmed.to_string()
    })
}

fn merge_claim_slot(slot: &mut Option<String>, incoming: String) -> bool {
    match slot {
        Some(existing) if *existing != incoming => false,
        Some(_) => true,
        None => {
            *slot = Some(incoming);
            true
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PdfaCaptureField {
    Part,
    Conformance,
}

struct XmpElementFrame<'a> {
    qname: &'a str,
    ns_uri: Option<String>,
    local: &'a str,
    ns_bindings: Vec<(Option<String>, String)>,
    is_top_rdf_description: bool,
    desc_part: Option<String>,
    desc_conformance: Option<String>,
    capture_field: Option<PdfaCaptureField>,
    capture_buf: String,
    capture_has_child: bool,
    strip_start: Option<usize>,
}

struct XmpXmlParser<'a> {
    input: &'a str,
    pos: usize,
    stack: Vec<XmpElementFrame<'a>>,
    saw_root: bool,
    claimed_part: Option<String>,
    claimed_conformance: Option<String>,
    strip_spans: Vec<(usize, usize)>,
}

impl<'a> XmpXmlParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            stack: Vec::new(),
            saw_root: false,
            claimed_part: None,
            claimed_conformance: None,
            strip_spans: Vec::new(),
        }
    }

    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn peek_char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while let Some(ch) = self.peek_char() {
            if is_xml_whitespace(ch) {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        self.pos > start
    }

    fn parse_name(&mut self) -> Option<&'a str> {
        let start = self.pos;
        let first = self.peek_char()?;
        if !is_xml_name_start(first) {
            return None;
        }
        self.pos += first.len_utf8();
        while let Some(ch) = self.peek_char() {
            if is_xml_name_char(ch) {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        Some(&self.input[start..self.pos])
    }

    fn resolve_ns(
        &self,
        local_bindings: &[(Option<String>, String)],
        prefix: Option<&str>,
    ) -> Option<Option<String>> {
        if let Some(p) = prefix {
            if p == "xml" {
                return Some(Some(XML_NS_URI.to_string()));
            }
            for (k, v) in local_bindings.iter().rev() {
                if k.as_deref() == Some(p) {
                    return Some(Some(v.clone()));
                }
            }
            for frame in self.stack.iter().rev() {
                for (k, v) in frame.ns_bindings.iter().rev() {
                    if k.as_deref() == Some(p) {
                        return Some(Some(v.clone()));
                    }
                }
            }
            None
        } else {
            for (k, v) in local_bindings.iter().rev() {
                if k.is_none() {
                    return Some((!v.is_empty()).then(|| v.clone()));
                }
            }
            for frame in self.stack.iter().rev() {
                for (k, v) in frame.ns_bindings.iter().rev() {
                    if k.is_none() {
                        return Some((!v.is_empty()).then(|| v.clone()));
                    }
                }
            }
            Some(None)
        }
    }

    fn parse_attr_value(&mut self) -> Option<String> {
        let quote = self.peek_char()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(ch) = self.peek_char() {
            if ch == quote {
                self.pos += 1;
                return Some(out);
            }
            if ch == '<' {
                return None;
            }
            if ch == '&' {
                self.pos += 1;
                let semi = self.rest().find(';')?;
                let entity = &self.rest()[..semi];
                let decoded = decode_xml_entity(entity)?;
                self.pos += semi + 1;
                out.push(decoded);
            } else {
                self.pos += ch.len_utf8();
                out.push(ch);
            }
        }
        None
    }

    fn parse_comment(&mut self) -> Option<()> {
        // Caller already verified prefix `<!--`.
        self.pos += 4;
        let end = self.rest().find("-->")?;
        if self.rest()[..end].contains("--") {
            return None;
        }
        self.pos += end + 3;
        Some(())
    }

    fn parse_pi(&mut self) -> Option<()> {
        // Caller already verified prefix `<?`.
        self.pos += 2;
        let _target = self.parse_name()?;
        let end = self.rest().find("?>")?;
        self.pos += end + 2;
        Some(())
    }

    fn parse_cdata(&mut self) -> Option<()> {
        if self.stack.is_empty() {
            return None;
        }
        // Caller already verified prefix `<![CDATA[`.
        self.pos += 9;
        let end = self.rest().find("]]>")?;
        let text = &self.rest()[..end];
        self.pos += end + 3;
        self.append_captured_text(text)
    }

    fn append_captured_text(&mut self, text: &str) -> Option<()> {
        let Some(top) = self.stack.last_mut() else {
            return Some(());
        };
        if top.capture_field.is_some() {
            if top.capture_has_child {
                return None;
            }
            // Keep bounded memory even for leading/trailing whitespace padding.
            for ch in text.chars() {
                if top.capture_buf.is_empty() && is_xml_whitespace(ch) {
                    continue;
                }
                if top.capture_buf.len() + ch.len_utf8() > MAX_PDFA_MARKER_TOKEN_BYTES * 2 {
                    if !is_xml_whitespace(ch) {
                        return None;
                    }
                    continue;
                }
                top.capture_buf.push(ch);
            }
        }
        Some(())
    }

    fn finish_frame(&mut self, frame: XmpElementFrame<'a>) -> Option<()> {
        if let Some(field) = frame.capture_field {
            if frame.capture_has_child {
                return None;
            }
            let uppercase = matches!(field, PdfaCaptureField::Conformance);
            let value = normalize_pdfa_token(&frame.capture_buf, uppercase)?;
            let parent = self.stack.last_mut()?;
            let target = match field {
                PdfaCaptureField::Part => &mut parent.desc_part,
                PdfaCaptureField::Conformance => &mut parent.desc_conformance,
            };
            if !merge_claim_slot(target, value) {
                return None;
            }
        }
        if frame.is_top_rdf_description {
            if let Some(part) = frame.desc_part {
                if !merge_claim_slot(&mut self.claimed_part, part) {
                    return None;
                }
            }
            if let Some(conf) = frame.desc_conformance {
                if !merge_claim_slot(&mut self.claimed_conformance, conf) {
                    return None;
                }
            }
        }
        Some(())
    }

    fn parse_start_tag(&mut self) -> Option<()> {
        if self.stack.is_empty() {
            if self.saw_root {
                return None;
            }
            self.saw_root = true;
        }
        if self.stack.len() >= MAX_XMP_XML_DEPTH {
            return None;
        }
        if let Some(parent) = self.stack.last_mut() {
            if parent.capture_field.is_some() {
                parent.capture_has_child = true;
                return None;
            }
        }
        let tag_start = self.pos;
        // Consume '<'.
        self.pos += 1;
        let qname = self.parse_name()?;
        let (el_prefix, el_local) = split_qname(qname)?;

        let mut raw_attrs: Vec<(&'a str, String, usize, usize)> = Vec::new();
        let mut raw_attr_names: HashSet<&'a str> = HashSet::new();
        let mut ns_bindings: Vec<(Option<String>, String)> = Vec::new();
        let mut pdfa_xmlns_spans: Vec<(usize, usize)> = Vec::new();
        let self_closing = loop {
            let ws_start = self.pos;
            let had_ws = self.skip_ws();
            if self.rest().starts_with("/>") {
                self.pos += 2;
                break true;
            }
            if self.rest().starts_with('>') {
                self.pos += 1;
                break false;
            }
            if !had_ws {
                return None;
            }
            let attr_name = self.parse_name()?;
            if !raw_attr_names.insert(attr_name) {
                return None;
            }
            self.skip_ws();
            if !self.rest().starts_with('=') {
                return None;
            }
            self.pos += 1;
            self.skip_ws();
            let attr_value = self.parse_attr_value()?;
            let attr_end = self.pos;
            if attr_name == "xmlns" {
                if attr_value == PDFA_ID_NS_URI {
                    pdfa_xmlns_spans.push((ws_start, attr_end));
                }
                ns_bindings.push((None, attr_value));
            } else if let Some(prefix) = attr_name.strip_prefix("xmlns:") {
                if prefix.is_empty()
                    || prefix.contains(':')
                    || prefix == "xmlns"
                    || attr_value.is_empty()
                {
                    return None;
                }
                if attr_value == PDFA_ID_NS_URI {
                    pdfa_xmlns_spans.push((ws_start, attr_end));
                }
                ns_bindings.push((Some(prefix.to_string()), attr_value));
            } else {
                raw_attrs.push((attr_name, attr_value, ws_start, attr_end));
            }
        };
        let tag_end = self.pos;

        let ns_uri = self.resolve_ns(&ns_bindings, el_prefix)?;
        let inside_stripped = self.stack.iter().any(|frame| frame.strip_start.is_some());
        let strip_this_element = !inside_stripped && ns_uri.as_deref() == Some(PDFA_ID_NS_URI);
        if !inside_stripped && !strip_this_element {
            self.strip_spans.extend(pdfa_xmlns_spans);
        }
        let mut seen_expanded_attrs: HashSet<(Option<String>, &str)> = HashSet::new();
        let is_top_rdf_description = ns_uri.as_deref() == Some(RDF_NS_URI)
            && el_local == "Description"
            && match self.stack.last() {
                None => true,
                Some(parent) => {
                    parent.ns_uri.as_deref() == Some(RDF_NS_URI) && parent.local == "RDF"
                }
            };
        let mut desc_part = None;
        let mut desc_conformance = None;

        for (attr_qname, attr_value, ws_start, attr_end) in raw_attrs {
            let (attr_prefix, attr_local) = split_qname(attr_qname)?;
            // Per Namespaces in XML 1.0, default namespace NEVER applies to unprefixed attributes.
            let attr_ns = match attr_prefix {
                Some(p) => self.resolve_ns(&ns_bindings, Some(p))?,
                None => None,
            };
            if !seen_expanded_attrs.insert((attr_ns.clone(), attr_local)) {
                return None;
            }
            if !inside_stripped && !strip_this_element && attr_ns.as_deref() == Some(PDFA_ID_NS_URI)
            {
                self.strip_spans.push((ws_start, attr_end));
            }
            if is_top_rdf_description && attr_ns.as_deref() == Some(PDFA_ID_NS_URI) {
                if attr_local == "part" {
                    let value = normalize_pdfa_token(&attr_value, false)?;
                    if !merge_claim_slot(&mut desc_part, value) {
                        return None;
                    }
                } else if attr_local == "conformance" {
                    let value = normalize_pdfa_token(&attr_value, true)?;
                    if !merge_claim_slot(&mut desc_conformance, value) {
                        return None;
                    }
                }
            }
        }

        let capture_field = if self
            .stack
            .last()
            .is_some_and(|parent| parent.is_top_rdf_description)
            && ns_uri.as_deref() == Some(PDFA_ID_NS_URI)
        {
            match el_local {
                "part" => Some(PdfaCaptureField::Part),
                "conformance" => Some(PdfaCaptureField::Conformance),
                _ => None,
            }
        } else {
            None
        };

        let frame = XmpElementFrame {
            qname,
            ns_uri,
            local: el_local,
            ns_bindings,
            is_top_rdf_description,
            desc_part,
            desc_conformance,
            capture_field,
            capture_buf: String::new(),
            capture_has_child: false,
            strip_start: strip_this_element.then_some(tag_start),
        };
        if self_closing {
            if strip_this_element {
                self.strip_spans.push((tag_start, tag_end));
            }
            self.finish_frame(frame)?;
        } else {
            self.stack.push(frame);
        }
        Some(())
    }

    fn parse_end_tag(&mut self) -> Option<()> {
        // Consume `</`.
        self.pos += 2;
        let qname = self.parse_name()?;
        self.skip_ws();
        if !self.rest().starts_with('>') {
            return None;
        }
        self.pos += 1;
        let end_tag_end = self.pos;
        let frame = self.stack.pop()?;
        if frame.qname != qname {
            return None;
        }
        if let Some(strip_start) = frame.strip_start {
            self.strip_spans.push((strip_start, end_tag_end));
        }
        self.finish_frame(frame)
    }

    fn parse_text(&mut self) -> Option<()> {
        let start = self.pos;
        let next_lt = self.rest().find('<').unwrap_or(self.rest().len());
        let raw = &self.input[start..start + next_lt];
        self.pos += next_lt;

        if self.stack.is_empty() {
            return raw.chars().all(is_xml_whitespace).then_some(());
        }

        // Always validate `]]>` prohibition and entity/character references even
        // outside captured elements so external/general entities fail closed.
        if raw.contains("]]>") {
            return None;
        }
        let capturing = self
            .stack
            .last()
            .is_some_and(|top| top.capture_field.is_some());
        let mut rest = raw;
        while let Some(amp) = rest.find('&') {
            if capturing {
                self.append_captured_text(&rest[..amp])?;
            }
            let after_amp = &rest[amp + 1..];
            let semi = after_amp.find(';')?;
            let decoded = decode_xml_entity(&after_amp[..semi])?;
            if capturing {
                let mut buf = [0u8; 4];
                self.append_captured_text(decoded.encode_utf8(&mut buf))?;
            }
            rest = &after_amp[semi + 1..];
        }
        if capturing && !rest.is_empty() {
            self.append_captured_text(rest)?;
        }
        Some(())
    }

    fn parse(mut self) -> Option<ParsedXmpPdfa> {
        while self.pos < self.input.len() {
            if self.rest().starts_with("<!--") {
                self.parse_comment()?;
            } else if self.rest().starts_with("<![CDATA[") {
                self.parse_cdata()?;
            } else if self.rest().starts_with("<!") {
                // Reject DOCTYPE, ENTITY, ELEMENT, ATTLIST, NOTATION declarations.
                return None;
            } else if self.rest().starts_with("<?") {
                self.parse_pi()?;
            } else if self.rest().starts_with("</") {
                self.parse_end_tag()?;
            } else if self.rest().starts_with('<') {
                self.parse_start_tag()?;
            } else {
                self.parse_text()?;
            }
        }
        if !self.stack.is_empty() || !self.saw_root {
            return None;
        }
        Some(ParsedXmpPdfa {
            part: self.claimed_part,
            conformance: self.claimed_conformance,
            strip_spans: self.strip_spans,
        })
    }
}

struct ParsedXmpPdfa {
    part: Option<String>,
    conformance: Option<String>,
    strip_spans: Vec<(usize, usize)>,
}

pub(crate) fn parse_xmp_pdfa_level(bytes: &[u8]) -> (Option<String>, PdfaMetadataReason) {
    let Some(text) = decode_xmp_text(bytes) else {
        return (None, PdfaMetadataReason::Malformed);
    };
    let Some(parsed) = XmpXmlParser::new(&text).parse() else {
        return (None, PdfaMetadataReason::Malformed);
    };
    match parsed.part {
        Some(part_value) => {
            let conformance_value = parsed.conformance.unwrap_or_default();
            (
                Some(format!("PDF/A-{part_value}{conformance_value}")),
                PdfaMetadataReason::Present,
            )
        }
        None => (None, PdfaMetadataReason::NoClaim),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StripXmpPdfaOutcome {
    NoClaim,
    Stripped(Vec<u8>),
    RemoveMetadata,
}

/// Removes `http://www.aiim.org/pdfa/ns/id/` elements, attributes, and
/// namespace declarations from an XMP packet while leaving all other metadata
/// bytes verbatim. Falls back to removing catalog `/Metadata` only when the
/// packet claimed PDF/A but stripping would leave invalid XML.
pub(crate) fn strip_xmp_pdfa_claims(bytes: &[u8]) -> StripXmpPdfaOutcome {
    let Some((encoding, text)) = decode_xmp_text_with_encoding(bytes) else {
        return StripXmpPdfaOutcome::NoClaim;
    };
    let Some(mut parsed) = XmpXmlParser::new(&text).parse() else {
        return StripXmpPdfaOutcome::NoClaim;
    };
    if parsed.part.is_none() && parsed.strip_spans.is_empty() {
        return StripXmpPdfaOutcome::NoClaim;
    }
    parsed.strip_spans.sort_unstable_by_key(|(start, _)| *start);
    let mut stripped = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (start, end) in parsed.strip_spans {
        if start < cursor || end > text.len() || start > end {
            return StripXmpPdfaOutcome::RemoveMetadata;
        }
        stripped.push_str(&text[cursor..start]);
        cursor = end;
    }
    stripped.push_str(&text[cursor..]);
    let encoded = encode_xmp_text(encoding, &stripped);
    match parse_xmp_pdfa_level(&encoded) {
        (None, PdfaMetadataReason::NoClaim) => StripXmpPdfaOutcome::Stripped(encoded),
        _ => StripXmpPdfaOutcome::RemoveMetadata,
    }
}

enum MetadataFilterSpec {
    Unfiltered,
    Direct,
    Resolved(Object),
    Invalid,
}

fn validate_metadata_filter(document: &Document, dict: &Dictionary) -> Result<MetadataFilterSpec> {
    let Ok(raw_filter) = dict.get(b"Filter") else {
        return Ok(MetadataFilterSpec::Unfiltered);
    };
    if matches!(raw_filter, Object::Null) {
        return Ok(MetadataFilterSpec::Unfiltered);
    }
    let was_indirect = matches!(raw_filter, Object::Reference(_));
    let Some((_, resolved)) = resolve_reference_with_id(document, raw_filter)? else {
        return Ok(MetadataFilterSpec::Invalid);
    };
    match resolved {
        Object::Null => Ok(MetadataFilterSpec::Unfiltered),
        Object::Name(name) => Ok(if was_indirect {
            MetadataFilterSpec::Resolved(Object::Name(name.clone()))
        } else {
            MetadataFilterSpec::Direct
        }),
        Object::Array(items) => {
            if items.is_empty() {
                return Ok(MetadataFilterSpec::Unfiltered);
            }
            let mut needs_replace = was_indirect;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if matches!(item, Object::Reference(_)) {
                    needs_replace = true;
                }
                let Some((_, resolved_item)) = resolve_reference_with_id(document, item)? else {
                    return Ok(MetadataFilterSpec::Invalid);
                };
                let Object::Name(name) = resolved_item else {
                    return Ok(MetadataFilterSpec::Invalid);
                };
                out.push(Object::Name(name.clone()));
            }
            Ok(if needs_replace {
                MetadataFilterSpec::Resolved(Object::Array(out))
            } else {
                MetadataFilterSpec::Direct
            })
        }
        _ => Ok(MetadataFilterSpec::Invalid),
    }
}

enum CatalogMetadataRead<'d> {
    Absent,
    TooLarge,
    Malformed,
    Bytes(std::borrow::Cow<'d, [u8]>),
}

fn read_catalog_metadata_bytes<'d>(
    document: &'d Document,
    catalog: &'d Dictionary,
    read_stream: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
) -> Result<CatalogMetadataRead<'d>> {
    let Ok(raw_metadata) = catalog.get(b"Metadata") else {
        return Ok(CatalogMetadataRead::Absent);
    };
    if matches!(raw_metadata, Object::Null) {
        return Ok(CatalogMetadataRead::Absent);
    }
    let Some((terminal_id, resolved)) = resolve_reference_with_id(document, raw_metadata)? else {
        return Ok(CatalogMetadataRead::Absent);
    };
    let Object::Stream(stream) = resolved else {
        return Ok(CatalogMetadataRead::Absent);
    };
    // Explicit check on already-materialized stream bytes because
    // `SourcePdf::with_bytes` bypasses its range cap for a borrowed stream.
    if stream.content.len() > MAX_CONFORMANCE_METADATA_BYTES {
        return Ok(CatalogMetadataRead::TooLarge);
    }
    let loaded = match terminal_id {
        Some(id) => match read_stream(id, stream, MAX_CONFORMANCE_METADATA_BYTES) {
            Ok(loaded) => loaded,
            Err(lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                ..
            })) => {
                return Ok(CatalogMetadataRead::TooLarge);
            }
            Err(lopdf::Error::IO(error)) => return Err(io_domain_error(error)),
            Err(error) => return Err(error.into()),
        },
        None => std::borrow::Cow::Borrowed(stream),
    };
    if loaded.content.len() > MAX_CONFORMANCE_METADATA_BYTES {
        return Ok(CatalogMetadataRead::TooLarge);
    }
    match validate_metadata_filter(document, &loaded.dict)? {
        MetadataFilterSpec::Unfiltered => Ok(CatalogMetadataRead::Bytes(match loaded {
            std::borrow::Cow::Borrowed(borrowed) => std::borrow::Cow::Borrowed(&borrowed.content),
            std::borrow::Cow::Owned(owned) => std::borrow::Cow::Owned(owned.content),
        })),
        MetadataFilterSpec::Invalid => Ok(CatalogMetadataRead::Malformed),
        spec @ (MetadataFilterSpec::Direct | MetadataFilterSpec::Resolved(_)) => {
            let mut stream_for_decode = loaded;
            if let MetadataFilterSpec::Resolved(resolved_filter) = spec {
                stream_for_decode
                    .to_mut()
                    .dict
                    .set(b"Filter", resolved_filter);
            }
            match decompressed_stream_with_limit_in_document(
                document,
                &stream_for_decode,
                MAX_CONFORMANCE_METADATA_BYTES,
            ) {
                Ok(decoded) => {
                    if decoded.len() > MAX_CONFORMANCE_METADATA_BYTES {
                        return Ok(CatalogMetadataRead::TooLarge);
                    }
                    Ok(CatalogMetadataRead::Bytes(std::borrow::Cow::Owned(decoded)))
                }
                Err(lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                    ..
                })) => Ok(CatalogMetadataRead::TooLarge),
                Err(_) => Ok(CatalogMetadataRead::Malformed),
            }
        }
    }
}

fn read_catalog_pdfa_level<'d>(
    document: &'d Document,
    catalog: &'d Dictionary,
    read_stream: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
) -> Result<(Option<String>, PdfaMetadataReason)> {
    match read_catalog_metadata_bytes(document, catalog, read_stream)? {
        CatalogMetadataRead::Absent => Ok((None, PdfaMetadataReason::Absent)),
        CatalogMetadataRead::TooLarge => Ok((None, PdfaMetadataReason::TooLarge)),
        CatalogMetadataRead::Malformed => Ok((None, PdfaMetadataReason::Malformed)),
        CatalogMetadataRead::Bytes(xmp_bytes) => Ok(parse_xmp_pdfa_level(&xmp_bytes)),
    }
}

/// Strips PDF/A identification claims from catalog `/Metadata` into
/// `incremental.new_document`. Returns `true` when the catalog was updated.
pub(crate) fn strip_catalog_pdfa_metadata(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
) -> Result<bool> {
    let Ok(catalog_id) = incremental
        .previous_document
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
    else {
        return Ok(false);
    };
    let outcome = {
        let catalog = incremental.previous_document.get_dictionary(catalog_id)?;
        let CatalogMetadataRead::Bytes(xmp_bytes) = read_catalog_metadata_bytes(
            &incremental.previous_document,
            catalog,
            |id, stream, max| {
                if !incremental.unavailable_base_streams.contains(&id) {
                    return Ok(std::borrow::Cow::Borrowed(stream));
                }
                let Some(source) = structural else {
                    return Ok(std::borrow::Cow::Borrowed(stream));
                };
                match source.raw_stream(id, max) {
                    Ok(bytes) => Ok(std::borrow::Cow::Owned(Stream::new(
                        stream.dict.clone(),
                        bytes,
                    ))),
                    Err(_) => Err(lopdf::Error::Decompress(
                        lopdf::DecompressError::MemoryLimitExceeded { limit: max },
                    )),
                }
            },
        )?
        else {
            return Ok(false);
        };
        strip_xmp_pdfa_claims(&xmp_bytes)
    };
    match outcome {
        StripXmpPdfaOutcome::NoClaim => Ok(false),
        StripXmpPdfaOutcome::Stripped(new_xmp) => {
            let new_meta_id = incremental.new_document.add_object(Stream::new(
                dictionary! {
                    "Type" => "Metadata",
                    "Subtype" => "XML",
                },
                new_xmp,
            ));
            incremental.opt_clone_object_to_new_document(catalog_id)?;
            incremental
                .new_document
                .get_dictionary_mut(catalog_id)?
                .set("Metadata", Object::Reference(new_meta_id));
            Ok(true)
        }
        StripXmpPdfaOutcome::RemoveMetadata => {
            incremental.opt_clone_object_to_new_document(catalog_id)?;
            incremental
                .new_document
                .get_dictionary_mut(catalog_id)?
                .remove(b"Metadata");
            Ok(true)
        }
    }
}

fn pdf_conformance_facts_with_reader<'d>(
    document: &'d Document,
    read_stream: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
) -> Result<PdfConformanceFacts> {
    let root = document
        .trailer
        .get(b"Root")
        .map_err(|error| format!("PDF trailer is missing /Root: {error}"))?;
    let catalog = required_dictionary(document, root, "catalog")?;
    let acro_form = optional_dictionary(document, catalog.get(b"AcroForm").ok())?;
    let struct_tree_root = optional_dictionary(document, catalog.get(b"StructTreeRoot").ok())?;
    let _perms = optional_dictionary(document, catalog.get(b"Perms").ok())?;
    let (pdfa_level, pdfa_metadata_reason) =
        read_catalog_pdfa_level(document, catalog, read_stream)?;
    let left_signatures = left_signatures(document);
    Ok(PdfConformanceFacts {
        is_signed: document.objects.values().any(|object| match object {
            Object::Dictionary(dictionary) => dictionary_is_signature(document, dictionary),
            Object::Stream(stream) => dictionary_is_signature(document, &stream.dict),
            _ => false,
        }),
        has_unreadable_signature: left_signatures.contains(&LeftSignature::Unreadable),
        has_missing_signature: left_signatures.contains(&LeftSignature::Missing),
        is_encrypted: document
            .trailer
            .get(b"Encrypt")
            .is_ok_and(|value| !matches!(value, Object::Null)),
        is_tagged: struct_tree_root.is_some(),
        has_acro_form: acro_form.is_some(),
        has_acro_form_fields: acro_form_has_fields(document, acro_form),
        has_xfa: acro_form_has_xfa(document, acro_form)?,
        needs_rendering: catalog_needs_rendering(document, catalog),
        pdfa_level,
        pdfa_metadata_reason,
    })
}

pub(crate) fn pdf_conformance_facts<S: ByteSource>(
    source: &SourcePdf<S>,
) -> Result<PdfConformanceFacts> {
    pdf_conformance_facts_with_reader(&source.document, |id, stream, max_bytes| {
        source.with_bytes(id, stream, max_bytes)
    })
}

pub(crate) fn pdf_conformance_facts_from_document(
    document: &Document,
) -> Result<PdfConformanceFacts> {
    pdf_conformance_facts_with_reader(document, |_, stream, _| {
        Ok(std::borrow::Cow::Borrowed(stream))
    })
}

fn verify_decrypted_conformance_completeness(document: &Document) -> Result<()> {
    for (&number, entry) in &document.reference_table.entries {
        if matches!(entry, lopdf::xref::XrefEntry::Compressed { .. })
            && !document.objects.contains_key(&(number, 0))
        {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                format!("Decrypted conformance load dropped compressed PDF object {number} 0"),
            ));
        }
    }
    let mut pending = Vec::new();
    let mut visited = HashSet::new();
    collect_references(&document.trailer, &mut pending);
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        if visited.len() > MAX_PDF_OBJECTS {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!("PDF exceeds the {MAX_PDF_OBJECTS}-object admission ceiling"),
            ));
        }
        if let Some(object) = document.objects.get(&id) {
            collect_object_references(object, &mut pending);
        } else if matches!(
            document.reference_table.entries.get(&id.0),
            Some(lopdf::xref::XrefEntry::Normal { generation, .. }) if *generation == id.1
        ) || matches!(
            document.reference_table.entries.get(&id.0),
            Some(lopdf::xref::XrefEntry::Compressed { .. }) if id.1 == 0
        ) {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                format!(
                    "Decrypted conformance load dropped reachable PDF object {} {}",
                    id.0, id.1
                ),
            ));
        }
    }
    Ok(())
}

fn try_empty_password_conformance_document<S: ByteSource>(
    bytes: &S,
    len: u64,
    encrypt_entry: Object,
) -> Result<Option<Document>> {
    let Ok(len_usize) = usize::try_from(len) else {
        return Ok(None);
    };
    if len_usize > MAX_ENCODED_PDF_BYTES {
        return Ok(None);
    }
    let mut data = Vec::new();
    data.try_reserve_exact(len_usize).map_err(|_| {
        domain_error(
            NativeErrorCode::TooLarge,
            "PDF input exceeds available memory",
        )
    })?;
    data.resize(len_usize, 0);
    bytes.read_at(0, &mut data).map_err(io_domain_error)?;
    match load_pdf_bytes_bounded(&data, Some("")) {
        Ok(mut document) => {
            if document.is_encrypted() {
                return Ok(None);
            }
            verify_decrypted_conformance_completeness(&document)?;
            document.trailer.set(b"Encrypt", encrypt_entry);
            Ok(Some(document))
        }
        Err(error)
            if error.downcast_ref::<NativeError>().is_some_and(|native| {
                matches!(native.code, NativeErrorCode::TooLarge | NativeErrorCode::Io)
            }) =>
        {
            Err(error)
        }
        Err(_) => Ok(None),
    }
}

pub(crate) fn pdf_conformance_facts_from_source<S: ByteSource>(
    bytes: &S,
    len: u64,
    strict: bool,
) -> Result<PdfConformanceFacts> {
    if strict {
        let mut facts = pdf_conformance_facts(&SourcePdf::open_strict_verify(bytes, len)?)?;
        check_missing_signatures(bytes, len, &mut facts)?;
        return Ok(facts);
    }
    match SourcePdf::open_conformance(bytes, len) {
        Ok(source) => {
            if let Some(encrypt_entry) = source
                .document
                .trailer
                .get(b"Encrypt")
                .ok()
                .filter(|value| !matches!(value, Object::Null))
                .cloned()
            {
                if let Some(decrypted) =
                    try_empty_password_conformance_document(bytes, len, encrypt_entry)?
                {
                    return pdf_conformance_facts_from_document(&decrypted);
                }
            }
            let mut facts = pdf_conformance_facts(&source)?;
            check_missing_signatures(bytes, len, &mut facts)?;
            Ok(facts)
        }
        Err(error) => {
            if error.downcast_ref::<NativeError>().is_some_and(|native| {
                matches!(native.code, NativeErrorCode::TooLarge | NativeErrorCode::Io)
            }) {
                return Err(error);
            }
            let encrypt_entry = match SourcePdf::trailer_encrypt_entry(bytes, len) {
                Ok(Some(entry)) => entry,
                Ok(None) => return Err(error),
                Err(probe_err)
                    if probe_err
                        .downcast_ref::<NativeError>()
                        .is_some_and(|native| {
                            matches!(native.code, NativeErrorCode::TooLarge | NativeErrorCode::Io)
                        }) =>
                {
                    return Err(probe_err);
                }
                Err(_) => return Err(error),
            };
            if len > MAX_ENCODED_PDF_BYTES as u64 {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    format!(
                        "Encrypted PDF input exceeds the {MAX_ENCODED_PDF_BYTES}-byte admission ceiling"
                    ),
                ));
            }
            match try_empty_password_conformance_document(bytes, len, encrypt_entry)? {
                Some(decrypted) => pdf_conformance_facts_from_document(&decrypted),
                None => Err(domain_error(
                    NativeErrorCode::NeedsPassword,
                    "The encrypted PDF requires a password to inspect conformance structure",
                )),
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn write_pdf_conformance(
    input_path: &Path,
    strict: bool,
    _with_markers: bool,
    markers_only: bool,
    output: &mut impl Write,
) -> Result<()> {
    let (file, len) = open_source_file(input_path)?;
    if markers_only {
        let markers = scan_pdf_marker_evidence(&file, len, false)?;
        serde_json::to_writer(output, &markers)?;
        return Ok(());
    }
    let facts = pdf_conformance_facts_from_source(&file, len, strict)?;
    serde_json::to_writer(output, &facts)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct CountingByteSource<'a> {
        bytes: &'a [u8],
        reads: Cell<usize>,
    }

    impl<'a> CountingByteSource<'a> {
        fn new(bytes: &'a [u8]) -> Self {
            Self {
                bytes,
                reads: Cell::new(0),
            }
        }
    }

    impl ByteSource for CountingByteSource<'_> {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
            self.reads.set(self.reads.get() + 1);
            self.bytes.read_at(offset, buffer)
        }

        fn copy_range(
            &self,
            offset: u64,
            len: u64,
            output: &mut impl Write,
        ) -> std::io::Result<()> {
            self.bytes.copy_range(offset, len, output)
        }
    }

    #[test]
    fn unsigned_signature_field_is_not_a_signed_document() {
        let document = Document::with_version("1.7");
        let mut field = Dictionary::new();
        field.set("FT", Object::Name(b"Sig".to_vec()));

        assert!(!dictionary_is_signature(&document, &field));
    }

    #[test]
    fn populated_signature_field_is_a_signed_document() {
        let mut document = Document::with_version("1.7");
        let signature_id = document.add_object(dictionary! {
            "Type" => "Sig",
            "ByteRange" => vec![0.into(), 10.into(), 20.into(), 30.into()],
            "Contents" => Object::String(Vec::new(), StringFormat::Hexadecimal),
        });
        let mut field = Dictionary::new();
        field.set("FT", Object::Name(b"Sig".to_vec()));
        field.set("V", Object::Reference(signature_id));

        assert!(dictionary_is_signature(&document, &field));
    }

    #[test]
    fn marker_scan_detects_pdfa_variants_and_encrypt() {
        for (payload, expected_encrypted, expected_level) in [
            (
                b"%PDF-1.7\nplain body\n%%EOF".as_slice(),
                false,
                None,
            ),
            (
                b"<pdfaid:part>1</pdfaid:part><pdfaid:conformance>b</pdfaid:conformance>".as_slice(),
                false,
                Some("PDF/A-1B"),
            ),
            (
                b"<PDFAID:PART>\t2\n</PDFAID:PART><PdfAid:Conformance>\r\x0c u \xA0</PdfAid:Conformance>"
                    .as_slice(),
                false,
                Some("PDF/A-2U"),
            ),
            (
                b"<pdfaid:conformance>b</pdfaid:conformance> filler <pdfaid:part>3</pdfaid:part>"
                    .as_slice(),
                false,
                Some("PDF/A-3B"),
            ),
            (
                b"<pdfaid:part>4</pdfaid:part>".as_slice(),
                false,
                Some("PDF/A-4"),
            ),
            (
                b"<pdfaid:part>4</pdfaid:part><pdfaid:conformance>f</pdfaid:conformance>".as_slice(),
                false,
                Some("PDF/A-4F"),
            ),
            (
                b"/Encrypted 1 0 R /Encrypt_Flag 2 0 R /Encrypt123 3 0 R".as_slice(),
                false,
                None,
            ),
            (
                b"/Encrypt 42 0 R".as_slice(),
                true,
                None,
            ),
            (
                b"trailing /Encrypt".as_slice(),
                true,
                None,
            ),
            (
                b"<pdfaid:part></pdfaid:part><pdfaid:part>a b</pdfaid:part><pdfaid:part>2</pdfaid:part><pdfaid:conformance>a</pdfaid:conformance>"
                    .as_slice(),
                false,
                Some("PDF/A-2A"),
            ),
            (
                b"<pdfaid:part>foo<pdfaid:part>2</pdfaid:part><pdfaid:conformance>bar <pdfaid:conformance>b</pdfaid:conformance>"
                    .as_slice(),
                false,
                Some("PDF/A-2B"),
            ),
            (
                b"<pdfaid:part>2</pdfaid:part><pdfaid:conformance>\x9A</pdfaid:conformance>"
                    .as_slice(),
                false,
                Some("PDF/A-2\u{0160}"),
            ),
        ] {
            for chunk_size in [1, 7, 64, PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES] {
                let evidence = scan_pdf_marker_evidence_with_chunk_size(
                    &payload,
                    payload.len() as u64,
                    false,
                    chunk_size,
                )
                .unwrap();
                assert_eq!(
                    evidence.is_encrypted, expected_encrypted,
                    "encrypt mismatch (chunk={chunk_size}) for {:?}",
                    String::from_utf8_lossy(payload)
                );
                assert_eq!(
                    evidence.pdfa_level.as_deref(),
                    expected_level,
                    "pdfa mismatch (chunk={chunk_size}) for {:?}",
                    String::from_utf8_lossy(payload)
                );
            }
        }
    }

    #[test]
    fn marker_scan_handles_chunk_boundary_splits_without_false_positives() {
        // Place `/Encrypt` split right across a 64-byte chunk edge.
        let mut encrypt_split = vec![b' '; 128];
        encrypt_split[60..75].copy_from_slice(b"/Encrypt 4 0 R ");
        let res = scan_pdf_marker_evidence_with_chunk_size(
            &encrypt_split.as_slice(),
            encrypt_split.len() as u64,
            false,
            64,
        )
        .unwrap();
        assert!(res.is_encrypted);

        // Place `/Encrypted` with `/Encrypt` ending AT the exact chunk edge (byte 64) and `ed` at byte 64.
        // Must NOT false-positive as `/Encrypt\b`.
        let mut encrypted_word_split = vec![b' '; 128];
        encrypted_word_split[56..66].copy_from_slice(b"/Encrypted");
        let res = scan_pdf_marker_evidence_with_chunk_size(
            &encrypted_word_split.as_slice(),
            encrypted_word_split.len() as u64,
            false,
            64,
        )
        .unwrap();
        assert!(!res.is_encrypted);

        // Split `<pdfaid:part>2</pdfaid:part>` and `<pdfaid:conformance>b</pdfaid:conformance>` across chunk edges.
        let part_tag = b"<pdfaid:part>2</pdfaid:part>";
        let conf_tag = b"<pdfaid:conformance>b</pdfaid:conformance>";
        let mut pdfa_split = vec![b' '; 256];
        pdfa_split[54..54 + part_tag.len()].copy_from_slice(part_tag);
        pdfa_split[178..178 + conf_tag.len()].copy_from_slice(conf_tag);
        let res = scan_pdf_marker_evidence_with_chunk_size(
            &pdfa_split.as_slice(),
            pdfa_split.len() as u64,
            false,
            64,
        )
        .unwrap();
        assert_eq!(res.pdfa_level.as_deref(), Some("PDF/A-2B"));

        // Arbitrary whitespace (9,000+ spaces) inside `<pdfaid:part>` spanning multiple chunk edges.
        let mut long_ws = Vec::new();
        long_ws.extend_from_slice(b"<pdfaid:part>");
        long_ws.resize(long_ws.len() + 9_500, b' ');
        long_ws.extend_from_slice(b"2");
        long_ws.resize(long_ws.len() + 5_000, b' ');
        long_ws.extend_from_slice(b"</pdfaid:part><pdfaid:conformance>");
        long_ws.resize(long_ws.len() + 5_000, b'\t');
        long_ws.extend_from_slice(b"b</pdfaid:conformance>");
        let res = scan_pdf_marker_evidence_with_chunk_size(
            &long_ws.as_slice(),
            long_ws.len() as u64,
            false,
            4096,
        )
        .unwrap();
        assert_eq!(res.pdfa_level.as_deref(), Some("PDF/A-2B"));
    }

    #[test]
    fn marker_scan_ignores_oversized_tokens_and_recovers_subsequent_valid_tags() {
        let mut huge_only = Vec::new();
        huge_only.extend_from_slice(b"<pdfaid:part>");
        huge_only.resize(huge_only.len() + 65_536, b'X');
        huge_only.extend_from_slice(b"</pdfaid:part>");
        let res = scan_pdf_marker_evidence_with_chunk_size(
            &huge_only.as_slice(),
            huge_only.len() as u64,
            false,
            4096,
        )
        .unwrap();
        assert_eq!(res.pdfa_level, None);

        let mut huge_then_valid = huge_only;
        huge_then_valid.extend_from_slice(
            b"<pdfaid:part>2</pdfaid:part><pdfaid:conformance>b</pdfaid:conformance>",
        );
        let res = scan_pdf_marker_evidence_with_chunk_size(
            &huge_then_valid.as_slice(),
            huge_then_valid.len() as u64,
            false,
            4096,
        )
        .unwrap();
        assert_eq!(res.pdfa_level.as_deref(), Some("PDF/A-2B"));
    }

    #[test]
    fn marker_scan_short_circuits_once_encrypted_and_pdfa_are_determined() {
        let mut data = vec![b' '; 64 * 10];
        let header = b"/Encrypt 5 0 R <pdfaid:part>2</pdfaid:part><pdfaid:conformance>b</pdfaid:conformance>";
        // Put everything in the first chunk (bytes 0..header.len()).
        data[..header.len()].copy_from_slice(header);
        let source = CountingByteSource::new(&data);
        let res = scan_pdf_marker_evidence_with_chunk_size(&source, data.len() as u64, false, 128)
            .unwrap();
        assert!(res.is_encrypted);
        assert_eq!(res.pdfa_level.as_deref(), Some("PDF/A-2B"));
        assert_eq!(
            source.reads.get(),
            1,
            "must short-circuit after the first chunk once both isEncrypted and pdfaLevel are known"
        );

        // When structural facts already proved encryption, finding PDF/A tags in chunk 0
        // short-circuits immediately without scanning for `/Encrypt`.
        let mut data_struct_enc = vec![b' '; 128 * 8];
        let xmp = b"<pdfaid:part>3</pdfaid:part><pdfaid:conformance>u</pdfaid:conformance>";
        data_struct_enc[..xmp.len()].copy_from_slice(xmp);
        let source_struct_enc = CountingByteSource::new(&data_struct_enc);
        let res = scan_pdf_marker_evidence_with_chunk_size(
            &source_struct_enc,
            data_struct_enc.len() as u64,
            true,
            128,
        )
        .unwrap();
        assert!(res.is_encrypted);
        assert_eq!(res.pdfa_level.as_deref(), Some("PDF/A-3U"));
        assert_eq!(source_struct_enc.reads.get(), 1);
    }

    #[test]
    fn marker_scan_propagates_truncated_source_as_io_error() {
        let bytes = b"%PDF-1.7\n".as_slice();
        let error = scan_pdf_marker_evidence_with_chunk_size(&bytes, 1024, false, 128)
            .expect_err("truncated source must fail closed");
        let native = error
            .downcast_ref::<NativeError>()
            .expect("expected NativeError");
        assert_eq!(native.code, NativeErrorCode::Io);
    }

    #[test]
    fn write_pdf_conformance_returns_authoritative_pdfa_and_keeps_markers_only_fallback() {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let xmp = br#"<?xpacket begin=''?><x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>2</pdfaid:part><pdfaid:conformance>b</pdfaid:conformance></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let metadata_id = document.add_object(Stream::new(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            xmp.to_vec(),
        ));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        });
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "Metadata" => metadata_id,
        });
        document.trailer.set("Root", catalog_id);

        let path = std::env::temp_dir().join(format!(
            "evb-conformance-with-markers-{}.pdf",
            std::process::id()
        ));
        document.save(&path).unwrap();

        let mut structural_out = Vec::new();
        let structural_result =
            write_pdf_conformance(&path, false, false, false, &mut structural_out);
        let mut full_out = Vec::new();
        let full_result = write_pdf_conformance(&path, false, true, false, &mut full_out);
        let mut markers_only_out = Vec::new();
        let markers_only_result =
            write_pdf_conformance(&path, false, false, true, &mut markers_only_out);
        let _ = std::fs::remove_file(&path);

        structural_result.unwrap();
        let structural_json: serde_json::Value = serde_json::from_slice(&structural_out).unwrap();
        assert_eq!(structural_json["pdfaLevel"], "PDF/A-2B");
        assert_eq!(structural_json["pdfaMetadataReason"], "present");
        assert_eq!(structural_json["isEncrypted"], false);

        full_result.unwrap();
        let full_json: serde_json::Value = serde_json::from_slice(&full_out).unwrap();
        assert_eq!(full_json, structural_json);

        markers_only_result.unwrap();
        let markers_json: serde_json::Value = serde_json::from_slice(&markers_only_out).unwrap();
        assert_eq!(markers_json["pdfaLevel"], "PDF/A-2B");
        assert_eq!(markers_json["isEncrypted"], false);
        assert!(markers_json.get("isSigned").is_none());
    }

    #[test]
    fn xfa_conformance_treats_null_and_dangling_as_absent_and_propagates_cycles() {
        let base_doc = |xfa: Option<Object>| {
            let mut document = Document::with_version("1.7");
            let pages_id = document.new_object_id();
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            });
            document.set_object(
                pages_id,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(page_id)],
                    "Count" => 1,
                },
            );
            let mut acro_form = dictionary! { "Fields" => Vec::<Object>::new() };
            if let Some(value) = xfa {
                acro_form.set("XFA", value);
            }
            let catalog_id = document.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
                "AcroForm" => acro_form,
            });
            document.trailer.set("Root", catalog_id);
            document
        };

        assert!(
            !pdf_conformance_facts_from_document(&base_doc(None))
                .unwrap()
                .has_xfa
        );
        assert!(
            !pdf_conformance_facts_from_document(&base_doc(Some(Object::Null)))
                .unwrap()
                .has_xfa
        );
        assert!(
            !pdf_conformance_facts_from_document(&base_doc(Some(Object::Reference((999_999, 0)))))
                .unwrap()
                .has_xfa
        );

        let mut indirect_null_doc = base_doc(None);
        let null_id = indirect_null_doc.add_object(Object::Null);
        let root_id = indirect_null_doc
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        indirect_null_doc
            .get_dictionary_mut(root_id)
            .unwrap()
            .get_mut(b"AcroForm")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("XFA", Object::Reference(null_id));
        assert!(
            !pdf_conformance_facts_from_document(&indirect_null_doc)
                .unwrap()
                .has_xfa
        );

        // Any non-null value, including a damaged packet, stays true.
        assert!(
            pdf_conformance_facts_from_document(&base_doc(Some(Object::Integer(42))))
                .unwrap()
                .has_xfa
        );
        assert!(
            pdf_conformance_facts_from_document(&base_doc(Some(Object::Array(vec![
                Object::string_literal("datasets"),
                Object::Reference((999_999, 0)),
            ]))))
            .unwrap()
            .has_xfa
        );

        // Reference cycle propagates an error rather than folding to absent.
        let mut cycle_doc = base_doc(None);
        let cycle_a = cycle_doc.new_object_id();
        let cycle_b = cycle_doc.new_object_id();
        cycle_doc.set_object(cycle_a, Object::Reference(cycle_b));
        cycle_doc.set_object(cycle_b, Object::Reference(cycle_a));
        let root_id = cycle_doc
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        cycle_doc
            .get_dictionary_mut(root_id)
            .unwrap()
            .get_mut(b"AcroForm")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("XFA", Object::Reference(cycle_a));
        let cycle_error = pdf_conformance_facts_from_document(&cycle_doc)
            .unwrap_err()
            .to_string();
        assert!(
            cycle_error.contains("reference cycle") || cycle_error.contains("dereference limit"),
            "{cycle_error}"
        );
    }
    #[test]
    fn needs_rendering_reads_booleans_and_never_fails_the_save_restriction_facts() {
        let doc_with = |needs_rendering: Option<Object>| {
            let mut document = Document::with_version("1.7");
            let pages_id = document.new_object_id();
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            });
            document.set_object(
                pages_id,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(page_id)],
                    "Count" => 1,
                },
            );
            let mut catalog = dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
                "AcroForm" => dictionary! {
                    "Fields" => Vec::<Object>::new(),
                    "XFA" => Object::string_literal("<xdp/>"),
                },
            };
            if let Some(value) = needs_rendering {
                catalog.set("NeedsRendering", value);
            }
            let catalog_id = document.add_object(catalog);
            document.trailer.set("Root", catalog_id);
            document
        };
        let needs_rendering = |document: &Document| {
            let facts = pdf_conformance_facts_from_document(document).unwrap();
            assert!(facts.has_xfa && facts.has_acro_form);
            facts.needs_rendering
        };
        let indirect = |value: Object| {
            let mut document = doc_with(None);
            let target = document.add_object(value);
            let middle = document.add_object(Object::Reference(target));
            let root = document
                .trailer
                .get(b"Root")
                .unwrap()
                .as_reference()
                .unwrap();
            document
                .get_dictionary_mut(root)
                .unwrap()
                .set("NeedsRendering", Object::Reference(middle));
            document
        };

        assert_eq!(needs_rendering(&doc_with(None)), Some(false));
        assert_eq!(
            needs_rendering(&doc_with(Some(Object::Boolean(true)))),
            Some(true)
        );
        assert_eq!(
            needs_rendering(&doc_with(Some(Object::Boolean(false)))),
            Some(false)
        );
        assert_eq!(
            needs_rendering(&indirect(Object::Boolean(true))),
            Some(true)
        );
        assert_eq!(
            needs_rendering(&indirect(Object::Boolean(false))),
            Some(false)
        );

        // Inconclusive values read as unknown instead of failing conformance.
        for value in [
            Object::Null,
            Object::Integer(1),
            Object::Name(b"true".to_vec()),
            Object::string_literal("true"),
            Object::Reference((999_999, 0)),
        ] {
            assert_eq!(needs_rendering(&doc_with(Some(value))), None);
        }
        assert_eq!(
            needs_rendering(&indirect(Object::Name(b"true".to_vec()))),
            None
        );

        let mut cycle_doc = doc_with(None);
        let cycle_a = cycle_doc.new_object_id();
        let cycle_b = cycle_doc.new_object_id();
        cycle_doc.set_object(cycle_a, Object::Reference(cycle_b));
        cycle_doc.set_object(cycle_b, Object::Reference(cycle_a));
        let root = cycle_doc
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        cycle_doc
            .get_dictionary_mut(root)
            .unwrap()
            .set("NeedsRendering", Object::Reference(cycle_a));
        assert_eq!(needs_rendering(&cycle_doc), None);
    }

    #[test]
    fn acro_form_fields_distinguishes_interactive_fields_from_document_signatures() {
        let mut doc = Document::with_version("1.7");
        let invisible = dictionary! { "FT" => "Sig", "Rect" => vec![0.into(), 0.into(), 0.0.into(), 0.0.into()] };
        let signature = doc.add_object(invisible.clone());
        let text = doc.add_object(dictionary! { "FT" => "Tx" });
        let check = |doc: &Document, fields: Object, flags: Object| {
            acro_form_has_fields(
                doc,
                Some(&dictionary! { "Fields" => fields, "SigFlags" => flags }),
            )
        };
        assert_eq!(acro_form_has_fields(&doc, None), Some(false));
        assert_eq!(
            acro_form_has_fields(
                &doc,
                Some(&dictionary! { "XFA" => Object::string_literal("<xdp/>") })
            ),
            Some(false)
        );
        for empty in [Object::Null, Object::Array(vec![])] {
            let id = doc.add_object(empty.clone());
            for fields in [empty, id.into()] {
                assert_eq!(check(&doc, fields, Object::Null), Some(false));
            }
        }
        let text_fields = doc.add_object(Object::Array(vec![text.into()]));
        assert_eq!(check(&doc, text_fields.into(), Object::Null), Some(true));
        let signatures = Object::Array(vec![signature.into()]);
        let indirect_flags = doc.add_object(Object::Integer(3));
        for flags in [Object::Null, 2.into()] {
            assert_eq!(check(&doc, signatures.clone(), flags), Some(true));
        }
        for flags in [1.into(), indirect_flags.into()] {
            assert_eq!(check(&doc, signatures.clone(), flags), Some(false));
        }

        let signed =
            |doc: &Document, fields: Vec<Object>| check(doc, Object::Array(fields), 1.into());
        assert_eq!(
            signed(&doc, vec![signature.into(), text.into()]),
            Some(true)
        );
        for rect in [
            None,
            Some(Object::Null),
            Some(Object::Array(vec![
                0.into(),
                0.into(),
                100.into(),
                50.into(),
            ])),
            Some(Object::Array(vec![
                0.into(),
                0.into(),
                0.5.into(),
                0.into(),
            ])),
        ] {
            let mut field = dictionary! { "FT" => "Sig" };
            if let Some(rect) = rect {
                field.set("Rect", rect);
            }
            let visible = doc.add_object(field);
            assert_eq!(signed(&doc, vec![visible.into()]), Some(true));
            assert_eq!(
                signed(&doc, vec![signature.into(), visible.into()]),
                Some(true)
            );
        }
        let root = doc.new_object_id();
        let parent = doc.new_object_id();
        let leaf = doc.add_object(dictionary! { "Parent" => parent, "Rect" => vec![0.into(); 4] });
        let kids = doc.add_object(Object::Array(vec![parent.into()]));
        doc.set_object(
            parent,
            dictionary! { "Parent" => root, "Kids" => vec![leaf.into()] },
        );
        doc.set_object(root, dictionary! { "FT" => "Sig", "Kids" => kids });
        assert_eq!(signed(&doc, vec![root.into()]), Some(false));
        doc.get_dictionary_mut(leaf).unwrap().set("FT", "Tx");
        assert_eq!(signed(&doc, vec![root.into()]), Some(true));

        let empty = dictionary! { "Kids" => Vec::<Object>::new() };
        assert_eq!(signed(&doc, vec![empty.into()]), Some(false));
        let mut null_kids = invisible;
        null_kids.set("Kids", Object::Null);
        assert_eq!(signed(&doc, vec![null_kids.into()]), Some(false));
        let orphan = doc.add_object(dictionary! { "Rect" => vec![0.into(); 4] });
        let root = dictionary! { "FT" => "Sig", "Kids" => vec![orphan.into()] };
        assert_eq!(signed(&doc, vec![root.into()]), Some(true));
    }

    #[test]
    fn malformed_form_fields_leave_other_conformance_facts_intact() {
        let mut doc = Document::with_version("1.7");
        let dangling = Object::Reference((999_999, 0));
        let sig = doc.add_object(dictionary! { "FT" => "Sig", "Rect" => vec![0.into(); 4] });
        let tx = doc.add_object(dictionary! { "FT" => "Tx" });
        let form = doc.add_object(dictionary! { "XFA" => Object::string_literal("<xdp/>") });
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "AcroForm" => form });
        doc.trailer.set("Root", catalog);
        for fields in [Object::Integer(42), dangling.clone()] {
            doc.get_dictionary_mut(form).unwrap().set("Fields", fields);
            let facts = pdf_conformance_facts_from_document(&doc).unwrap();
            assert!(facts.has_acro_form && facts.has_xfa);
            assert_eq!(facts.has_acro_form_fields, None);
        }
        let bad_flags = dictionary! { "Fields" => vec![sig.into()], "SigFlags" => "bad" };
        assert_eq!(acro_form_has_fields(&doc, Some(&bad_flags)), None);
        let signed = |doc: &Document, fields: Vec<Object>| {
            acro_form_has_fields(
                doc,
                Some(&dictionary! { "Fields" => fields, "SigFlags" => 1 }),
            )
        };
        assert_eq!(signed(&doc, vec![sig.into(), dangling.clone()]), None);
        assert_eq!(signed(&doc, vec![dangling, tx.into()]), Some(true));
        for invalid in [
            dictionary! { "FT" => 42, "Rect" => vec![0.into(); 4] },
            dictionary! { "FT" => "Sig", "Rect" => vec![0.into(); 3] },
            dictionary! { "FT" => "Sig", "Rect" => vec![0.into(), 0.into(), 0.into(), Object::Null] },
            dictionary! { "Kids" => 42 },
            dictionary! { "Parent" => 42 },
        ] {
            assert_eq!(signed(&doc, vec![invalid.into()]), None);
        }
        let a = doc.new_object_id();
        let b = doc.new_object_id();
        doc.set_object(a, dictionary! { "Kids" => vec![b.into()] });
        doc.set_object(b, dictionary! { "Kids" => vec![a.into()] });
        assert_eq!(signed(&doc, vec![a.into()]), None);
        doc.set_object(
            a,
            dictionary! { "Parent" => b, "Rect" => vec![0.into(); 4] },
        );
        doc.set_object(b, dictionary! { "Parent" => a });
        assert_eq!(signed(&doc, vec![a.into()]), None);
        // A deep tree and a shallow branching DAG separately exercise both bounds.
        for (depth, fanout) in [(12, 1), (7, 4)] {
            let mut level = sig;
            for _ in 0..depth {
                level = doc
                    .add_object(dictionary! { "Kids" => vec![Object::Reference(level); fanout] });
            }
            assert_eq!(signed(&doc, vec![level.into()]), None);
        }
    }

    #[test]
    fn acro_form_fields_source_path_avoids_reading_xfa_payload() {
        use std::cell::RefCell;

        struct RangeTrackingSource<'a> {
            bytes: &'a [u8],
            ranges: RefCell<Vec<(u64, u64)>>,
        }

        impl ByteSource for RangeTrackingSource<'_> {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                self.ranges
                    .borrow_mut()
                    .push((offset, offset + buffer.len() as u64));
                self.bytes.read_at(offset, buffer)
            }

            fn copy_range(
                &self,
                offset: u64,
                len: u64,
                output: &mut impl Write,
            ) -> std::io::Result<()> {
                self.ranges.borrow_mut().push((offset, offset + len));
                self.bytes.copy_range(offset, len, output)
            }
        }

        let xfa_marker = b"XFA-SENTINEL-PAYLOAD-DO-NOT-READ";
        let mut xfa_payload = Vec::with_capacity(256 * 1024);
        while xfa_payload.len() < 256 * 1024 {
            xfa_payload.extend_from_slice(xfa_marker);
        }

        let build_xfa_pdf = |fields: Vec<Object>, sig_flags: Option<i64>| -> Vec<u8> {
            let mut document = Document::with_version("1.7");
            let pages_id = document.new_object_id();
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            });
            document.set_object(
                pages_id,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(page_id)],
                    "Count" => 1,
                },
            );
            let xfa_stream_id =
                document.add_object(Stream::new(dictionary! {}, xfa_payload.clone()));
            let mut acro_form = dictionary! {
                "XFA" => Object::Reference(xfa_stream_id),
                "Fields" => fields,
            };
            if let Some(flags) = sig_flags {
                acro_form.set("SigFlags", flags);
            }
            let catalog_id = document.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
                "AcroForm" => acro_form,
            });
            document.trailer.set("Root", catalog_id);
            let mut out = Vec::new();
            document.save_to(&mut out).unwrap();
            out
        };

        // Pure XFA (empty /Fields)
        let pure_xfa_bytes = build_xfa_pdf(Vec::new(), None);
        let payload_start = pure_xfa_bytes
            .windows(xfa_marker.len())
            .position(|w| w == xfa_marker)
            .expect("XFA payload must exist in serialized PDF") as u64;
        // Stay well outside the 64 KiB header/trailer read windows.
        let payload_mid_start = payload_start + 96 * 1024;
        let payload_mid_end = payload_start + xfa_payload.len() as u64 - 96 * 1024;

        let tracked = RangeTrackingSource {
            bytes: &pure_xfa_bytes,
            ranges: RefCell::new(Vec::new()),
        };
        let source = SourcePdf::open_conformance(&tracked, pure_xfa_bytes.len() as u64).unwrap();
        let reads_after_open = tracked.ranges.borrow().len();
        let facts = pdf_conformance_facts(&source).unwrap();
        assert_eq!(
            tracked.ranges.borrow().len(),
            reads_after_open,
            "pdf_conformance_facts must not issue additional reads for /XFA or /Fields"
        );
        assert!(facts.has_xfa);
        assert!(facts.has_acro_form);
        assert_eq!(facts.has_acro_form_fields, Some(false));
        for &(start, end) in tracked.ranges.borrow().iter() {
            assert!(
                end <= payload_mid_start || start >= payload_mid_end,
                "conformance source read overlapped XFA stream body: [{start}..{end}) vs [{payload_mid_start}..{payload_mid_end})"
            );
        }

        // Strict verify path agrees
        let strict_facts = pdf_conformance_facts_from_source(
            &pure_xfa_bytes.as_slice(),
            pure_xfa_bytes.len() as u64,
            true,
        )
        .unwrap();
        assert_eq!(strict_facts.has_acro_form_fields, Some(false));

        // Hybrid XFA + interactive text field
        let hybrid_bytes =
            build_xfa_pdf(vec![Object::Dictionary(dictionary! { "FT" => "Tx" })], None);
        let hybrid_facts = pdf_conformance_facts_from_source(
            &hybrid_bytes.as_slice(),
            hybrid_bytes.len() as u64,
            false,
        )
        .unwrap();
        assert!(hybrid_facts.has_xfa);
        assert_eq!(hybrid_facts.has_acro_form_fields, Some(true));

        // Pure XFA + invisible document signature under /SigFlags 1
        let signed_xfa_bytes = build_xfa_pdf(
            vec![Object::Dictionary(dictionary! {
                "FT" => "Sig",
                "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()],
            })],
            Some(1),
        );
        let signed_xfa_facts = pdf_conformance_facts_from_source(
            &signed_xfa_bytes.as_slice(),
            signed_xfa_bytes.len() as u64,
            false,
        )
        .unwrap();
        assert!(signed_xfa_facts.has_xfa);
        assert_eq!(signed_xfa_facts.has_acro_form_fields, Some(false));
    }

    #[test]
    fn encrypted_conformance_fails_closed_for_compressed_objects_and_allows_direct_only() {
        let encrypt_dict = concat!(
            "<< /Filter /Standard /V 5 /R 6 /Length 256 /P -4 ",
            "/O <",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "00000000000000000000000000000000",
            "> ",
            "/U <",
            "1111111111111111111111111111111111111111111111111111111111111111",
            "11111111111111111111111111111111",
            "> ",
            "/OE <2222222222222222222222222222222222222222222222222222222222222222> ",
            "/UE <3333333333333333333333333333333333333333333333333333333333333333> ",
            "/Perms <44444444444444444444444444444444> ",
            "/StmF /StdCF /StrF /StdCF ",
            "/CF << /StdCF << /AuthEvent /DocOpen /CFM /AESV3 /Length 32 >> >> >>"
        )
        .as_bytes();

        let build_encrypted_xref_pdf = |direct_objects: &[(u32, Vec<u8>)],
                                        compressed_members: &[(u32, u32, u16)]|
         -> Vec<u8> {
            let mut pdf = b"%PDF-1.7\n%\xf0\xf1\xf2\xf3\n".to_vec();
            let max_direct = direct_objects.iter().map(|(id, _)| *id).max().unwrap_or(0);
            let max_compressed = compressed_members
                .iter()
                .map(|(id, _, _)| *id)
                .max()
                .unwrap_or(0);
            let encrypt_id = max_direct.max(max_compressed) + 1;
            let xref_id = encrypt_id + 1;
            let size = xref_id + 1;

            let mut offsets = vec![None; size as usize];
            for (id, body) in direct_objects {
                offsets[*id as usize] = Some(pdf.len() as u32);
                pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
                pdf.extend_from_slice(body);
                pdf.extend_from_slice(b"\nendobj\n");
            }
            offsets[encrypt_id as usize] = Some(pdf.len() as u32);
            pdf.extend_from_slice(format!("{encrypt_id} 0 obj\n").as_bytes());
            pdf.extend_from_slice(encrypt_dict);
            pdf.extend_from_slice(b"\nendobj\n");

            let xref_pos = pdf.len() as u32;
            offsets[xref_id as usize] = Some(xref_pos);

            let mut xref_rows = Vec::new();
            let push_row = |rows: &mut Vec<u8>, kind: u8, f2: u32, f3: u16| {
                rows.push(kind);
                rows.extend_from_slice(&f2.to_be_bytes());
                rows.extend_from_slice(&f3.to_be_bytes());
            };
            push_row(&mut xref_rows, 0, 0, 65535);
            for num in 1..size {
                if let Some(&(_, container, slot)) =
                    compressed_members.iter().find(|(id, _, _)| *id == num)
                {
                    push_row(&mut xref_rows, 2, container, slot);
                } else if let Some(offset) = offsets[num as usize] {
                    push_row(&mut xref_rows, 1, offset, 0);
                } else {
                    push_row(&mut xref_rows, 0, 0, 65535);
                }
            }

            pdf.extend_from_slice(
                    format!(
                        "{xref_id} 0 obj\n<< /Type /XRef /Size {size} /W [1 4 2] /Root 1 0 R /Encrypt {encrypt_id} 0 R /ID [<00112233445566778899aabbccddeeff><00112233445566778899aabbccddeeff>] /Length {} >>\nstream\n",
                        xref_rows.len()
                    )
                    .as_bytes(),
                );
            pdf.extend_from_slice(&xref_rows);
            pdf.extend_from_slice(
                format!("\nendstream\nendobj\nstartxref\n{xref_pos}\n%%EOF\n").as_bytes(),
            );
            pdf
        };

        let make_objstm = |filter: &str, payload: &[u8]| -> Vec<u8> {
            let mut out = format!(
                "<< /Type /ObjStm /N 2 /First 9 {filter} /Length {} >>\nstream\n",
                payload.len()
            )
            .into_bytes();
            out.extend_from_slice(payload);
            out.extend_from_slice(b"\nendstream");
            out
        };

        // 1. FlateDecode ciphertext whose bytes starting at offset 2 accidentally
        //    decode via lopdf's raw-deflate fallback to >= /First (9) garbage bytes.
        let mut raw_deflate_trigger = vec![0xde, 0xad, 0x01, 0x10, 0x00, 0xef, 0xff];
        raw_deflate_trigger.extend_from_slice(&[0xaa; 16]);
        let flate_objstm_pdf = build_encrypted_xref_pdf(
            &[
                (1, b"<< /Type /Catalog /Pages 3 0 R >>".to_vec()),
                (2, make_objstm("/Filter /FlateDecode", &raw_deflate_trigger)),
            ],
            &[(3, 2, 0), (4, 2, 1)],
        );

        // 2. Unfiltered encrypted object stream (no /Filter at all, length >= /First).
        let unfiltered_objstm_pdf = build_encrypted_xref_pdf(
            &[
                (1, b"<< /Type /Catalog /Pages 3 0 R >>".to_vec()),
                (2, make_objstm("", &[0xbb; 32])),
            ],
            &[(3, 2, 0), (4, 2, 1)],
        );

        // 3. Direct catalog/pages/page, with only an unreachable orphan object in an
        //    encrypted object stream (could conceal an orphan /Type /Sig dictionary).
        let orphan_compressed_pdf = build_encrypted_xref_pdf(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (2, b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec()),
                (
                    3,
                    b"<< /Type /Page /Parent 2 0 R /Resources << >> /MediaBox [0 0 200 200] >>"
                        .to_vec(),
                ),
                (4, make_objstm("/Filter /FlateDecode", &raw_deflate_trigger)),
            ],
            &[(5, 4, 0)],
        );

        for (label, pdf) in [
            ("flate-raw-deflate-fallback-objstm", flate_objstm_pdf),
            ("unfiltered-objstm", unfiltered_objstm_pdf),
            ("orphan-compressed-member", orphan_compressed_pdf),
        ] {
            for strict in [false, true] {
                let err =
                    pdf_conformance_facts_from_source(&pdf.as_slice(), pdf.len() as u64, strict)
                        .expect_err(&format!(
                            "{label} (strict={strict}) must fail closed with NeedsPassword"
                        ));
                let native = err.downcast_ref::<NativeError>().unwrap_or_else(|| {
                    panic!("{label} (strict={strict}) expected NativeError: {err}")
                });
                assert_eq!(
                    native.code,
                    NativeErrorCode::NeedsPassword,
                    "{label} (strict={strict}) returned wrong error code: {err}"
                );
            }
        }

        // 4. Encrypted PDF with only direct objects (no compressed objects) still
        //    succeeds and reports isEncrypted: true.
        let direct_only_pdf = build_encrypted_xref_pdf(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (2, b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec()),
                (
                    3,
                    b"<< /Type /Page /Parent 2 0 R /Resources << >> /MediaBox [0 0 200 200] >>"
                        .to_vec(),
                ),
            ],
            &[],
        );
        let direct_facts = pdf_conformance_facts_from_source(
            &direct_only_pdf.as_slice(),
            direct_only_pdf.len() as u64,
            false,
        )
        .expect("direct-only encrypted PDF should still inspect conformance facts");
        assert!(direct_facts.is_encrypted);
        assert!(!direct_facts.is_signed);
        assert!(!direct_facts.is_tagged);
        assert!(!direct_facts.has_acro_form);
    }

    /// lopdf leaves out an object it cannot parse, although the index lists it.
    #[test]
    fn a_signature_with_damaged_bytes_is_no_empty_field() {
        let mut document = Document::with_version("1.5");
        let signature = document.add_object(dictionary! {
            "Type" => "Sig", "Contents" => Object::string_literal("signature"),
        });
        document.add_object(dictionary! {"FT" => "Sig", "V" => Object::Reference(signature)});
        let pages = document.new_object_id();
        let page = document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 9.into(), 9.into()],
        });
        document.set_object(
            pages,
            dictionary! {"Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1},
        );
        let root = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
        document.trailer.set("Root", root);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        let whole = Document::load_mem(&bytes).unwrap();
        assert!(
            pdf_conformance_facts_from_document(&whole)
                .unwrap()
                .is_signed
        );

        let header = format!("{} 0 obj", signature.0);
        let at = bytes
            .windows(header.len())
            .position(|part| part == header.as_bytes())
            .unwrap()
            + header.len();
        let end = at
            + bytes[at..]
                .windows(6)
                .position(|part| part == b"endobj")
                .unwrap();
        bytes[at..end].fill(b')');
        let mut damaged = Document::load_mem(&bytes).unwrap();
        assert!(damaged.xref_recovery.is_none());
        assert!(!damaged.objects.contains_key(&signature));
        let facts = pdf_conformance_facts_from_document(&damaged).unwrap();
        assert!(!facts.is_signed && facts.has_unreadable_signature && !facts.has_missing_signature);
        // The reader of the operation passes over a damaged object that the trailer does not reach.
        let len = bytes.len() as u64;
        let facts = pdf_conformance_facts_from_source(&bytes.as_slice(), len, false).unwrap();
        assert!(!facts.is_signed && facts.has_unreadable_signature);

        // An index that does not list the object, or lists another generation, makes the field empty.
        damaged.reference_table.entries.insert(
            signature.0,
            lopdf::xref::XrefEntry::Normal {
                offset: 9,
                generation: 1,
            },
        );
        let facts = pdf_conformance_facts_from_document(&damaged).unwrap();
        assert!(!facts.has_unreadable_signature && facts.has_missing_signature);
        damaged.reference_table.entries.remove(&signature.0);
        let facts = pdf_conformance_facts_from_document(&damaged).unwrap();
        assert!(!facts.has_unreadable_signature && facts.has_missing_signature);
    }

    #[test]
    fn strip_xmp_pdfa_claims_removes_pdfa_while_preserving_other_metadata() {
        let ia_xmp = br#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
  <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
    <rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/">
      <dc:title>Historic Book</dc:title>
    </rdf:Description>
    <rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/">
      <pdfaid:part>3</pdfaid:part>
      <pdfaid:conformance>B</pdfaid:conformance>
    </rdf:Description>
  </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;
        assert_eq!(
            parse_xmp_pdfa_level(ia_xmp),
            (Some("PDF/A-3B".to_string()), PdfaMetadataReason::Present)
        );
        let StripXmpPdfaOutcome::Stripped(stripped) = strip_xmp_pdfa_claims(ia_xmp) else {
            panic!("expected element-form XMP to be stripped");
        };
        let stripped_str = std::str::from_utf8(&stripped).unwrap();
        assert!(stripped_str.contains("<dc:title>Historic Book</dc:title>"));
        assert!(!stripped_str.contains("pdfaid"));
        assert!(!stripped_str.contains(PDFA_ID_NS_URI));
        assert_eq!(
            parse_xmp_pdfa_level(&stripped),
            (None, PdfaMetadataReason::NoClaim)
        );

        // Attribute form on rdf:Description with shared attributes kept intact.
        let attr_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="2" pdfaid:conformance="u" dc:format="application/pdf"/></rdf:RDF></x:xmpmeta>"#;
        let StripXmpPdfaOutcome::Stripped(attr_stripped) = strip_xmp_pdfa_claims(attr_xmp) else {
            panic!("expected attribute-form XMP to be stripped");
        };
        let attr_str = std::str::from_utf8(&attr_stripped).unwrap();
        assert!(attr_str.contains(r#"dc:format="application/pdf""#));
        assert!(!attr_str.contains("pdfaid"));
        assert_eq!(
            parse_xmp_pdfa_level(&attr_stripped),
            (None, PdfaMetadataReason::NoClaim)
        );

        // Default-namespace PDF/A claim and UTF-16BE encoding.
        let default_ns_str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns="http://www.aiim.org/pdfa/ns/id/"><part>1</part><conformance>b</conformance></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let utf16be = encode_xmp_text(XmpEncoding::Utf16Be, default_ns_str);
        assert_eq!(
            parse_xmp_pdfa_level(&utf16be),
            (Some("PDF/A-1B".to_string()), PdfaMetadataReason::Present)
        );
        let StripXmpPdfaOutcome::Stripped(utf16_stripped) = strip_xmp_pdfa_claims(&utf16be) else {
            panic!("expected UTF-16BE XMP to be stripped");
        };
        assert!(utf16_stripped.starts_with(&[0xFE, 0xFF]));
        assert_eq!(
            parse_xmp_pdfa_level(&utf16_stripped),
            (None, PdfaMetadataReason::NoClaim)
        );

        // Non-PDF/A XMP returns NoClaim.
        let plain_xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Plain</dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(
            strip_xmp_pdfa_claims(plain_xmp),
            StripXmpPdfaOutcome::NoClaim
        );
    }
}
