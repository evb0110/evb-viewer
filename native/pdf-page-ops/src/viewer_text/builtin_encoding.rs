//! Built-in encoding extraction for embedded PostScript Type 1 (`/FontFile`)
//! and CFF / OpenType-CFF (`/FontFile3`) font programs used by `viewer_text`.

use std::collections::HashMap;

use lopdf::{Dictionary, Document, Object};
use skrifa::font::{Blob, Format, Kind};
use skrifa::{Font, GlyphSource, GlyphSourceOrder};

use super::fonts::BaseSimpleEncoding;
use super::pdf_helpers::{read_and_decode_stream, resolve_name, resolve_object};
use super::Decline;
use crate::pdf_source::{ByteSource, SourcePdf};

/// Maximum encoded/decoded bytes read for a single embedded font program when
/// extracting its built-in encoding.
pub(super) const MAX_FONT_PROGRAM_BYTES: usize = 2 * 1024 * 1024;
/// Maximum cumulative embedded font program bytes read per page.
pub(super) const MAX_TOTAL_FONT_PROGRAM_BYTES: usize = 8 * 1024 * 1024;
/// Maximum clear-text Type 1 header slice scanned for `/Encoding`.
const MAX_TYPE1_HEADER_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug)]
pub(super) enum BuiltInPsEncoding {
    Standard,
    GlyphNames(HashMap<u8, Vec<u8>>),
}

/// Extracts the built-in encoding from an embedded Type 1 (`/FontFile`) or
/// CFF (`/FontFile3` `/Type1C` / `/OpenType`) font program referenced by
/// `descriptor`. Returns `Ok(None)` when no valid Type 1 / CFF program is
/// present or when a stream cannot be parsed as a PostScript font program.
pub(super) fn load_embedded_ps_builtin_encoding<S: ByteSource>(
    pdf: &SourcePdf<S>,
    descriptor: &Dictionary,
    remaining_font_bytes: &mut usize,
) -> Result<Option<BuiltInPsEncoding>, Decline> {
    let document = &pdf.document;
    if let Some((stream_id, stream)) = resolve_descriptor_stream(document, descriptor, b"FontFile")
    {
        let limit = MAX_FONT_PROGRAM_BYTES.min(*remaining_font_bytes);
        if limit == 0 {
            return Err(Decline::BudgetExceeded);
        }
        let Ok(bytes) = read_and_decode_stream(pdf, stream_id, stream, limit, limit) else {
            return Ok(None);
        };
        *remaining_font_bytes = remaining_font_bytes
            .checked_sub(bytes.len())
            .ok_or(Decline::BudgetExceeded)?;
        let len1 = stream
            .dict
            .get(b"Length1")
            .ok()
            .and_then(|v| resolve_object(document, v))
            .and_then(|(_, o)| o.as_i64().ok())
            .and_then(|v| usize::try_from(v).ok());
        return Ok(parse_type1_builtin_encoding(&bytes, len1));
    }

    if let Some((stream_id, stream)) = resolve_descriptor_stream(document, descriptor, b"FontFile3")
    {
        let subtype = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|v| resolve_name(document, v));
        let is_opentype = match subtype {
            Some(b"Type1C") => false,
            Some(b"OpenType") => true,
            _ => return Ok(None),
        };
        let limit = MAX_FONT_PROGRAM_BYTES.min(*remaining_font_bytes);
        if limit == 0 {
            return Err(Decline::BudgetExceeded);
        }
        let Ok(bytes) = read_and_decode_stream(pdf, stream_id, stream, limit, limit) else {
            return Ok(None);
        };
        *remaining_font_bytes = remaining_font_bytes
            .checked_sub(bytes.len())
            .ok_or(Decline::BudgetExceeded)?;
        return Ok(parse_cff_builtin_encoding(bytes, is_opentype));
    }

    Ok(None)
}

fn resolve_descriptor_stream<'a>(
    document: &'a Document,
    descriptor: &'a Dictionary,
    key: &[u8],
) -> Option<(Option<lopdf::ObjectId>, &'a lopdf::Stream)> {
    let raw = descriptor.get(key).ok()?;
    let (id, resolved) = resolve_object(document, raw)?;
    match resolved {
        lopdf::Object::Stream(stream) => Some((id, stream)),
        _ => None,
    }
}

/// Extracts the clear-text ASCII header segment from PFB, PFA, or raw PDF
/// `/FontFile` bytes without decrypting `eexec`.
fn extract_type1_header(bytes: &[u8], length1: Option<usize>) -> &[u8] {
    // PFB format: 0x80, segment type (1 = ASCII), 4-byte LE length.
    if bytes.len() >= 6 && bytes[0] == 0x80 && bytes[1] == 0x01 {
        let seg_len = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]) as usize;
        let end = 6usize
            .saturating_add(seg_len)
            .min(bytes.len())
            .min(6 + MAX_TYPE1_HEADER_BYTES);
        return &bytes[6..end];
    }
    let cap = length1
        .filter(|&l| l > 0 && l <= bytes.len())
        .unwrap_or(bytes.len())
        .min(MAX_TYPE1_HEADER_BYTES);
    &bytes[..cap]
}

#[derive(Debug, PartialEq, Eq)]
enum PsToken<'a> {
    Name(&'a [u8]),
    Word(&'a [u8]),
    LBracket,
    RBracket,
}

fn next_ps_token<'a>(data: &'a [u8], pos: &mut usize) -> Option<PsToken<'a>> {
    let len = data.len();
    loop {
        while *pos < len && is_ps_whitespace(data[*pos]) {
            *pos += 1;
        }
        if *pos >= len {
            return None;
        }
        match data[*pos] {
            b'%' => {
                while *pos < len && data[*pos] != b'\n' && data[*pos] != b'\r' {
                    *pos += 1;
                }
            }
            b'(' => {
                // Skip PostScript string literal with balanced parens & escapes.
                *pos += 1;
                let mut depth = 1usize;
                while *pos < len && depth > 0 {
                    match data[*pos] {
                        b'\\' => *pos = (*pos + 2).min(len),
                        b'(' => {
                            depth += 1;
                            *pos += 1;
                        }
                        b')' => {
                            depth -= 1;
                            *pos += 1;
                        }
                        _ => *pos += 1,
                    }
                }
            }
            b'[' => {
                *pos += 1;
                return Some(PsToken::LBracket);
            }
            b']' => {
                *pos += 1;
                return Some(PsToken::RBracket);
            }
            b')' | b'{' | b'}' | b'<' | b'>' => {
                // Skip unmatched/brace/angle delimiters (we only need tokens around /Encoding).
                *pos += 1;
            }
            b'/' => {
                *pos += 1;
                let start = *pos;
                while *pos < len && !is_ps_delimiter(data[*pos]) {
                    *pos += 1;
                }
                return Some(PsToken::Name(&data[start..*pos]));
            }
            _ => {
                let start = *pos;
                while *pos < len && !is_ps_delimiter(data[*pos]) {
                    *pos += 1;
                }
                if *pos == start {
                    // Defensive progress guard so unexpected delimiters never loop.
                    *pos += 1;
                    continue;
                }
                return Some(PsToken::Word(&data[start..*pos]));
            }
        }
    }
}

fn is_ps_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x00 | 0x0C)
}

fn is_ps_delimiter(b: u8) -> bool {
    is_ps_whitespace(b)
        || matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

pub(super) fn parse_type1_builtin_encoding(
    bytes: &[u8],
    length1: Option<usize>,
) -> Option<BuiltInPsEncoding> {
    let header = extract_type1_header(bytes, length1);
    let mut pos = 0usize;
    while let Some(tok) = next_ps_token(header, &mut pos) {
        if tok == PsToken::Word(b"eexec") {
            return None;
        }
        if tok != PsToken::Name(b"Encoding") {
            continue;
        }
        let next = next_ps_token(header, &mut pos)?;
        match next {
            PsToken::Word(b"StandardEncoding") => return Some(BuiltInPsEncoding::Standard),
            PsToken::LBracket => {
                let mut map = HashMap::new();
                let mut code = 0usize;
                while let Some(item) = next_ps_token(header, &mut pos) {
                    match item {
                        PsToken::RBracket => break,
                        PsToken::Name(glyph_name) => {
                            if code <= 255 && glyph_name != b".notdef" {
                                map.insert(code as u8, glyph_name.to_vec());
                            }
                            code = code.saturating_add(1);
                        }
                        PsToken::Word(b"eexec") => break,
                        _ => {}
                    }
                }
                return (!map.is_empty()).then_some(BuiltInPsEncoding::GlyphNames(map));
            }
            PsToken::Word(word) if word.iter().all(u8::is_ascii_digit) => {
                // `/Encoding 256 array ... dup <code> /<name> put ... def`
                let mut map = HashMap::new();
                while let Some(item) = next_ps_token(header, &mut pos) {
                    match item {
                        PsToken::Word(b"def") | PsToken::Word(b"eexec") => break,
                        PsToken::Word(b"dup") => {
                            let Some(PsToken::Word(code_bytes)) = next_ps_token(header, &mut pos)
                            else {
                                continue;
                            };
                            let Some(code) = std::str::from_utf8(code_bytes)
                                .ok()
                                .and_then(|s| s.parse::<u16>().ok())
                                .and_then(|c| u8::try_from(c).ok())
                            else {
                                continue;
                            };
                            let Some(PsToken::Name(glyph_name)) = next_ps_token(header, &mut pos)
                            else {
                                continue;
                            };
                            if matches!(
                                next_ps_token(header, &mut pos),
                                Some(PsToken::Word(b"put"))
                            ) {
                                if glyph_name == b".notdef" {
                                    map.remove(&code);
                                } else {
                                    map.insert(code, glyph_name.to_vec());
                                }
                            }
                        }
                        _ => {}
                    }
                }
                return (!map.is_empty()).then_some(BuiltInPsEncoding::GlyphNames(map));
            }
            _ => {}
        }
    }
    None
}

fn parse_cff_builtin_encoding(bytes: Vec<u8>, is_opentype: bool) -> Option<BuiltInPsEncoding> {
    let expected_format = if is_opentype {
        Format::Sfnt(1)
    } else {
        Format::Cff(1)
    };
    let blob = Blob::from(bytes);
    if Format::new(blob.as_ref()) != Some(expected_format) {
        return None;
    }
    let font = Font::new(blob, 0)?;
    if font.is_cid_keyed() {
        return None;
    }
    let mut map = HashMap::new();
    match font.kind() {
        Kind::Cff(cff, _) => {
            let enc = cff.encoding()?;
            for code in 0u8..=u8::MAX {
                if let Some(gid) = enc.map(code) {
                    if gid.to_u32() != 0 {
                        if let Some(name) = font.glyph_name(gid) {
                            let bytes = name.as_str().as_bytes();
                            if !bytes.is_empty() && bytes != b".notdef" {
                                map.insert(code, bytes.to_vec());
                            }
                        }
                    }
                }
            }
        }
        Kind::Sfnt(..) => {
            let outlines = font.outline_glyphs_with(GlyphSourceOrder::new(&[GlyphSource::Cff]));
            let cff = outlines.cff_font()?;
            if cff.is_cid() {
                return None;
            }
            let enc = cff.encoding()?;
            for code in 0u8..=u8::MAX {
                if let Some(gid) = enc.map(code) {
                    if gid.to_u32() != 0 {
                        if let Some(name) = font.glyph_name(gid) {
                            let bytes = name.as_str().as_bytes();
                            if !bytes.is_empty() && bytes != b".notdef" {
                                map.insert(code, bytes.to_vec());
                            }
                        }
                    }
                }
            }
        }
        _ => return None,
    }
    (!map.is_empty()).then_some(BuiltInPsEncoding::GlyphNames(map))
}

pub(super) fn resolve_builtin_to_base_or_map(
    builtin: BuiltInPsEncoding,
    resolve_name_fn: impl Fn(&[u8], u8) -> Option<String>,
) -> (Option<BaseSimpleEncoding>, HashMap<u8, Option<String>>) {
    match builtin {
        BuiltInPsEncoding::Standard => (Some(BaseSimpleEncoding::Standard), HashMap::new()),
        BuiltInPsEncoding::GlyphNames(names) => {
            let resolved = names
                .into_iter()
                .map(|(code, name)| (code, resolve_name_fn(&name, code)))
                .collect();
            (None, resolved)
        }
    }
}

/// Checks whether a font dictionary in `pdf_source` needs its `/FontFile` or
/// `/FontFile3` stream metadata loaded so `viewer_text` can extract its
/// built-in Type 1 / CFF encoding on demand.
pub(crate) fn font_needs_builtin_ps_encoding_skeleton(
    document: &Document,
    font_dict: &Dictionary,
) -> bool {
    let is_type1 = font_dict
        .get(b"Subtype")
        .ok()
        .and_then(|v| resolve_object(document, v))
        .is_some_and(|(_, obj)| matches!(obj, Object::Name(s) if s == b"Type1"));
    if !is_type1 {
        return false;
    }
    let has_to_unicode = font_dict
        .get(b"ToUnicode")
        .ok()
        .and_then(|v| resolve_object(document, v))
        .is_some_and(|(_, obj)| !matches!(obj, Object::Null));
    if has_to_unicode {
        return false;
    }
    let has_explicit_base_encoding = match font_dict
        .get(b"Encoding")
        .ok()
        .and_then(|v| resolve_object(document, v))
    {
        Some((_, Object::Name(_))) => true,
        Some((_, Object::Dictionary(enc))) => enc
            .get(b"BaseEncoding")
            .ok()
            .and_then(|v| resolve_object(document, v))
            .is_some_and(|(_, obj)| matches!(obj, Object::Name(_))),
        _ => false,
    };
    !has_explicit_base_encoding
}
