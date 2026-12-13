//! Vertical writing mode (`Identity-V` and embedded `WMode=0/1` CMap streams)
//! and CID vertical metrics (`/DW2`, `/W2`, and `/DW`/`/W`) for `viewer_text`.

use std::collections::HashMap;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use super::cjk_cmap::{AdobeCjkCollection, PredefinedCjkCMap};
use super::pdf_helpers::{read_and_decode_stream, resolve_name, resolve_number, resolve_object};
use super::{Decline, MAX_CMAP_BYTES, MAX_CMAP_ENTRIES, MAX_CMAP_RANGES, MAX_CMAP_TOKENS};
use crate::pdf_source::{ByteSource, SourcePdf};

/// Default PDF vertical displacement `w1y` (ISO 32000-1 §9.7.4.3: `/DW2 [880 -1000]`).
const DEFAULT_VERTICAL_W1Y: f64 = -1000.0;
/// Default PDF horizontal CID width (ISO 32000-1 §9.7.4.3: `/DW 1000`).
const DEFAULT_HORIZONTAL_WIDTH: f64 = 1000.0;
/// Maximum `begincodespacerange` entries per encoding CMap stream.
const MAX_CODESPACE_RANGES: usize = 256;

#[derive(Clone, Debug)]
struct LinearCidRange {
    seq: u32,
    lo: u16,
    hi: u16,
    dst_cid: u16,
}

#[derive(Clone, Debug)]
enum Type0EncodingCMap {
    IdentityV,
    Predefined(PredefinedCjkCMap),
    Stream {
        vertical: bool,
        code_len: u8,
        codespace_1: Vec<(u8, u8)>,
        codespace_2: Vec<([u8; 2], [u8; 2])>,
        singles: HashMap<u16, (u32, u16)>,
        ranges: Vec<LinearCidRange>,
        use_identity: bool,
    },
}

impl Type0EncodingCMap {
    fn is_vertical(&self) -> bool {
        match self {
            Self::IdentityV => true,
            Self::Predefined(cmap) => cmap.is_vertical(),
            Self::Stream { vertical, .. } => *vertical,
        }
    }

    fn code_len(&self) -> u8 {
        match self {
            Self::IdentityV | Self::Predefined(_) => 2,
            Self::Stream { code_len, .. } => *code_len,
        }
    }

    fn predefined_collection(&self) -> Option<AdobeCjkCollection> {
        match self {
            Self::Predefined(cmap) => Some(cmap.collection()),
            Self::IdentityV | Self::Stream { .. } => None,
        }
    }

    fn lookup_cid(&self, code: u16) -> Option<u16> {
        match self {
            Self::IdentityV => Some(code),
            Self::Predefined(_) => None,
            Self::Stream {
                singles,
                ranges,
                use_identity,
                ..
            } => {
                let single = singles.get(&code);
                let single_seq = single.map(|(seq, _)| *seq);
                let idx = ranges.partition_point(|r| r.hi < code);
                if let Some(range) = ranges.get(idx) {
                    if code >= range.lo
                        && code <= range.hi
                        && single_seq.is_none_or(|seq| range.seq >= seq)
                    {
                        return range.dst_cid.checked_add(code - range.lo);
                    }
                }
                if let Some((_, cid)) = single {
                    return Some(*cid);
                }
                if *use_identity {
                    return Some(code);
                }
                None
            }
        }
    }
}

#[derive(Clone, Debug)]
enum CidAdvanceMetrics {
    Vertical {
        default_w1y: f64,
        w2_w1y: HashMap<u16, f64>,
    },
    Horizontal {
        default_width: f64,
        widths: HashMap<u16, f64>,
    },
}

impl CidAdvanceMetrics {
    fn advance(&self, cid: u16) -> f64 {
        match self {
            Self::Vertical {
                default_w1y,
                w2_w1y,
            } => w2_w1y.get(&cid).copied().unwrap_or(*default_w1y),
            Self::Horizontal {
                default_width,
                widths,
            } => widths.get(&cid).copied().unwrap_or(*default_width),
        }
    }
}

/// Decoded `Type0` encoding CMap + CID metrics for `Identity-V` and embedded
/// CMap stream encodings (`WMode = 0` or `WMode = 1`).
#[derive(Clone, Debug)]
pub(super) struct Type0CMapFont {
    encoding: Type0EncodingCMap,
    metrics: CidAdvanceMetrics,
}

impl Type0CMapFont {
    pub(super) fn is_vertical(&self) -> bool {
        self.encoding.is_vertical()
    }

    pub(super) fn code_len(&self) -> u8 {
        self.encoding.code_len()
    }

    pub(super) fn predefined_collection(&self) -> Option<AdobeCjkCollection> {
        self.encoding.predefined_collection()
    }

    /// Matches PDF.js `buildTextContentItem` (`originalCharCode === 0x20`).
    pub(super) fn word_spacing_applies(&self, code: u32) -> bool {
        code == 0x20
    }

    /// Reads character codes using the encoding CMap, resolves each code to its
    /// CID, looks up the CID's advance (`w1y` for vertical, `w0` for horizontal),
    /// and enforces the page glyph budget.
    pub(super) fn decode_glyphs(
        &self,
        bytes: &[u8],
        glyphs_left: &mut usize,
    ) -> Result<Vec<(u32, u16, f64)>, Decline> {
        match &self.encoding {
            Type0EncodingCMap::IdentityV => {
                if !bytes.len().is_multiple_of(2) {
                    return Err(Decline::MalformedOperator);
                }
                let count = bytes.len() / 2;
                *glyphs_left = glyphs_left
                    .checked_sub(count)
                    .ok_or(Decline::BudgetExceeded)?;
                let mut out = Vec::with_capacity(count);
                for pair in bytes.chunks_exact(2) {
                    let code = u16::from_be_bytes([pair[0], pair[1]]);
                    out.push((u32::from(code), code, self.metrics.advance(code)));
                }
                Ok(out)
            }
            Type0EncodingCMap::Predefined(predefined) => {
                let mut out = Vec::new();
                let mut offset = 0usize;
                while offset < bytes.len() {
                    let (code, cid, step) = predefined.decode_next(bytes, offset)?;
                    *glyphs_left = glyphs_left.checked_sub(1).ok_or(Decline::BudgetExceeded)?;
                    out.push((code, cid, self.metrics.advance(cid)));
                    offset += step;
                }
                Ok(out)
            }
            Type0EncodingCMap::Stream {
                codespace_1,
                codespace_2,
                ..
            } => {
                let mut out = Vec::new();
                let mut offset = 0usize;
                while offset < bytes.len() {
                    let (code, step) = if !codespace_1.is_empty() {
                        let b = bytes[offset];
                        if codespace_1.iter().any(|&(lo, hi)| b >= lo && b <= hi) {
                            (u16::from(b), 1usize)
                        } else {
                            return Err(Decline::MalformedOperator);
                        }
                    } else {
                        if offset + 2 > bytes.len() {
                            return Err(Decline::MalformedOperator);
                        }
                        let b0 = bytes[offset];
                        let b1 = bytes[offset + 1];
                        if codespace_2.iter().any(|&(lo, hi)| {
                            b0 >= lo[0] && b0 <= hi[0] && b1 >= lo[1] && b1 <= hi[1]
                        }) {
                            (u16::from_be_bytes([b0, b1]), 2usize)
                        } else {
                            return Err(Decline::MalformedOperator);
                        }
                    };
                    *glyphs_left = glyphs_left.checked_sub(1).ok_or(Decline::BudgetExceeded)?;
                    let cid = self
                        .encoding
                        .lookup_cid(code)
                        .ok_or(Decline::UnmappedCharacterCode)?;
                    out.push((u32::from(code), cid, self.metrics.advance(cid)));
                    offset += step;
                }
                Ok(out)
            }
        }
    }
}

/// Loads a `Type0` font with `/Encoding /Identity-V`, a predefined CJK CMap
/// name, or an embedded CMap stream.
pub(super) fn load_type0_cmap_font<S: ByteSource>(
    pdf: &SourcePdf<S>,
    descendant: &Dictionary,
    encoding_id: Option<ObjectId>,
    encoding_obj: &Object,
    remaining_cmap_bytes: &mut usize,
) -> Result<Type0CMapFont, Decline> {
    let document = &pdf.document;
    let encoding = match encoding_obj {
        Object::Name(name) if name == b"Identity-V" => Type0EncodingCMap::IdentityV,
        Object::Name(name) => PredefinedCjkCMap::load(name)
            .map(Type0EncodingCMap::Predefined)
            .ok_or(Decline::UnsupportedEncoding)?,
        Object::Stream(stream) => {
            parse_encoding_cmap_stream(pdf, encoding_id, stream, remaining_cmap_bytes)?
        }
        _ => return Err(Decline::UnsupportedEncoding),
    };

    // Pre-validate /DW and /W types so malformed horizontal entries fail closed
    // even on vertical fonts, matching the horizontal Identity-H validator.
    validate_dw_and_w_types(document, descendant)?;

    let metrics = if encoding.is_vertical() {
        parse_vertical_cid_metrics(document, descendant)?
    } else {
        parse_horizontal_cid_metrics(document, descendant)?
    };

    Ok(Type0CMapFont { encoding, metrics })
}

fn validate_dw_and_w_types(document: &Document, descendant: &Dictionary) -> Result<(), Decline> {
    if let Ok(raw_dw) = descendant.get(b"DW") {
        let (_, resolved) =
            resolve_object(document, raw_dw).ok_or(Decline::UnsupportedFontMetrics)?;
        if !matches!(resolved, Object::Null) && resolve_number(document, raw_dw).is_none() {
            return Err(Decline::UnsupportedFontMetrics);
        }
    }
    if let Ok(raw_w) = descendant.get(b"W") {
        let (_, resolved) =
            resolve_object(document, raw_w).ok_or(Decline::UnsupportedFontMetrics)?;
        if !matches!(resolved, Object::Null | Object::Array(_)) {
            return Err(Decline::UnsupportedFontMetrics);
        }
    }
    Ok(())
}

fn parse_horizontal_cid_metrics(
    document: &Document,
    descendant: &Dictionary,
) -> Result<CidAdvanceMetrics, Decline> {
    let default_width = match descendant.get(b"DW") {
        Ok(raw) => {
            let (_, resolved) =
                resolve_object(document, raw).ok_or(Decline::UnsupportedFontMetrics)?;
            match resolved {
                Object::Null => DEFAULT_HORIZONTAL_WIDTH,
                _ => resolve_number(document, raw).ok_or(Decline::UnsupportedFontMetrics)?,
            }
        }
        Err(_) => DEFAULT_HORIZONTAL_WIDTH,
    };
    let mut widths = HashMap::new();
    let mut remaining = usize::from(u16::MAX) + 1;
    if let Ok(raw_w) = descendant.get(b"W") {
        let (_, resolved) =
            resolve_object(document, raw_w).ok_or(Decline::UnsupportedFontMetrics)?;
        match resolved {
            Object::Null => {}
            Object::Array(entries) => {
                let mut index = 0usize;
                while index < entries.len() {
                    let first = resolve_cid_u16(document, &entries[index])?;
                    index += 1;
                    let next = entries.get(index).ok_or(Decline::UnsupportedFontMetrics)?;
                    let (_, next_resolved) =
                        resolve_object(document, next).ok_or(Decline::UnsupportedFontMetrics)?;
                    match next_resolved {
                        Object::Array(arr) => {
                            remaining = remaining
                                .checked_sub(arr.len())
                                .ok_or(Decline::BudgetExceeded)?;
                            for (offset, item) in arr.iter().enumerate() {
                                let code = u16::try_from(u32::from(first) + offset as u32)
                                    .map_err(|_| Decline::UnsupportedFontMetrics)?;
                                let width = resolve_number(document, item)
                                    .ok_or(Decline::UnsupportedFontMetrics)?;
                                widths.insert(code, width);
                            }
                            index += 1;
                        }
                        Object::Integer(last_raw) => {
                            let last = u16::try_from(*last_raw)
                                .map_err(|_| Decline::UnsupportedFontMetrics)?;
                            if last < first {
                                return Err(Decline::UnsupportedFontMetrics);
                            }
                            let width_obj = entries
                                .get(index + 1)
                                .ok_or(Decline::UnsupportedFontMetrics)?;
                            let width = resolve_number(document, width_obj)
                                .ok_or(Decline::UnsupportedFontMetrics)?;
                            remaining = remaining
                                .checked_sub(usize::from(last - first) + 1)
                                .ok_or(Decline::BudgetExceeded)?;
                            for code in first..=last {
                                widths.insert(code, width);
                            }
                            index += 2;
                        }
                        _ => return Err(Decline::UnsupportedFontMetrics),
                    }
                }
            }
            _ => return Err(Decline::UnsupportedFontMetrics),
        }
    }
    Ok(CidAdvanceMetrics::Horizontal {
        default_width,
        widths,
    })
}

fn parse_vertical_cid_metrics(
    document: &Document,
    descendant: &Dictionary,
) -> Result<CidAdvanceMetrics, Decline> {
    let default_w1y = match descendant.get(b"DW2") {
        Ok(raw_dw2) => {
            let (_, resolved) =
                resolve_object(document, raw_dw2).ok_or(Decline::UnsupportedFontMetrics)?;
            match resolved {
                Object::Null => DEFAULT_VERTICAL_W1Y,
                Object::Array(items) if items.len() == 2 => {
                    let _vy = resolve_number(document, &items[0])
                        .ok_or(Decline::UnsupportedFontMetrics)?;
                    resolve_number(document, &items[1]).ok_or(Decline::UnsupportedFontMetrics)?
                }
                _ => return Err(Decline::UnsupportedFontMetrics),
            }
        }
        Err(_) => DEFAULT_VERTICAL_W1Y,
    };

    let mut w2_w1y = HashMap::new();
    let mut remaining = usize::from(u16::MAX) + 1;
    if let Ok(raw_w2) = descendant.get(b"W2") {
        let (_, resolved) =
            resolve_object(document, raw_w2).ok_or(Decline::UnsupportedFontMetrics)?;
        match resolved {
            Object::Null => {}
            Object::Array(entries) => {
                let mut index = 0usize;
                while index < entries.len() {
                    let first = resolve_cid_u16(document, &entries[index])?;
                    index += 1;
                    let next = entries.get(index).ok_or(Decline::UnsupportedFontMetrics)?;
                    let (_, next_resolved) =
                        resolve_object(document, next).ok_or(Decline::UnsupportedFontMetrics)?;
                    match next_resolved {
                        Object::Array(triples) => {
                            if !triples.len().is_multiple_of(3) {
                                return Err(Decline::UnsupportedFontMetrics);
                            }
                            let count = triples.len() / 3;
                            remaining = remaining
                                .checked_sub(count)
                                .ok_or(Decline::BudgetExceeded)?;
                            for (offset, triple) in triples.chunks_exact(3).enumerate() {
                                let code = u16::try_from(u32::from(first) + offset as u32)
                                    .map_err(|_| Decline::UnsupportedFontMetrics)?;
                                let w1y = resolve_number(document, &triple[0])
                                    .ok_or(Decline::UnsupportedFontMetrics)?;
                                let _vx = resolve_number(document, &triple[1])
                                    .ok_or(Decline::UnsupportedFontMetrics)?;
                                let _vy = resolve_number(document, &triple[2])
                                    .ok_or(Decline::UnsupportedFontMetrics)?;
                                w2_w1y.insert(code, w1y);
                            }
                            index += 1;
                        }
                        Object::Integer(last_raw) => {
                            let last = u16::try_from(*last_raw)
                                .map_err(|_| Decline::UnsupportedFontMetrics)?;
                            if last < first {
                                return Err(Decline::UnsupportedFontMetrics);
                            }
                            let w1y_obj = entries
                                .get(index + 1)
                                .ok_or(Decline::UnsupportedFontMetrics)?;
                            let vx_obj = entries
                                .get(index + 2)
                                .ok_or(Decline::UnsupportedFontMetrics)?;
                            let vy_obj = entries
                                .get(index + 3)
                                .ok_or(Decline::UnsupportedFontMetrics)?;
                            let w1y = resolve_number(document, w1y_obj)
                                .ok_or(Decline::UnsupportedFontMetrics)?;
                            let _vx = resolve_number(document, vx_obj)
                                .ok_or(Decline::UnsupportedFontMetrics)?;
                            let _vy = resolve_number(document, vy_obj)
                                .ok_or(Decline::UnsupportedFontMetrics)?;
                            remaining = remaining
                                .checked_sub(usize::from(last - first) + 1)
                                .ok_or(Decline::BudgetExceeded)?;
                            for code in first..=last {
                                w2_w1y.insert(code, w1y);
                            }
                            index += 4;
                        }
                        _ => return Err(Decline::UnsupportedFontMetrics),
                    }
                }
            }
            _ => return Err(Decline::UnsupportedFontMetrics),
        }
    }

    Ok(CidAdvanceMetrics::Vertical {
        default_w1y,
        w2_w1y,
    })
}

fn resolve_cid_u16(document: &Document, object: &Object) -> Result<u16, Decline> {
    let (_, resolved) = resolve_object(document, object).ok_or(Decline::UnsupportedFontMetrics)?;
    let raw = resolved
        .as_i64()
        .map_err(|_| Decline::UnsupportedFontMetrics)?;
    u16::try_from(raw).map_err(|_| Decline::UnsupportedFontMetrics)
}

fn parse_encoding_cmap_stream<S: ByteSource>(
    pdf: &SourcePdf<S>,
    stream_id: Option<ObjectId>,
    stream: &Stream,
    remaining_cmap_bytes: &mut usize,
) -> Result<Type0EncodingCMap, Decline> {
    let document = &pdf.document;
    if let Ok(raw_type) = stream.dict.get(b"Type") {
        let (_, resolved) =
            resolve_object(document, raw_type).ok_or(Decline::UnsupportedEncoding)?;
        if !matches!(resolved, Object::Null) && resolve_name(document, raw_type) != Some(b"CMap") {
            return Err(Decline::UnsupportedEncoding);
        }
    }

    let dict_wmode = match stream.dict.get(b"WMode") {
        Ok(raw_wmode) => {
            let (_, resolved) =
                resolve_object(document, raw_wmode).ok_or(Decline::UnsupportedEncoding)?;
            match resolved {
                Object::Null => None,
                Object::Integer(0) => Some(0u8),
                Object::Integer(1) => Some(1u8),
                _ => return Err(Decline::UnsupportedEncoding),
            }
        }
        Err(_) => None,
    };

    // Fail closed on stream-dictionary `/UseCMap`: PDF.js passes `useCMap: null`
    // for font encoding streams and only reads embedded `usecmap` operators.
    if let Ok(raw_use_cmap) = stream.dict.get(b"UseCMap") {
        let (_, resolved) =
            resolve_object(document, raw_use_cmap).ok_or(Decline::UnsupportedEncoding)?;
        if !matches!(resolved, Object::Null) {
            return Err(Decline::UnsupportedEncoding);
        }
    }

    let budget = MAX_CMAP_BYTES.min(*remaining_cmap_bytes);
    let bytes = read_and_decode_stream(pdf, stream_id, stream, MAX_CMAP_BYTES, budget)?;
    *remaining_cmap_bytes = remaining_cmap_bytes
        .checked_sub(bytes.len())
        .ok_or(Decline::BudgetExceeded)?;

    parse_encoding_cmap_bytes(&bytes, dict_wmode)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EncToken {
    Hex(Vec<u8>),
    Name(Vec<u8>),
    Word(Vec<u8>),
    Other,
}

struct EncLexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    tokens_emitted: usize,
    max_tokens: usize,
}

impl<'a> EncLexer<'a> {
    fn new(bytes: &'a [u8], max_tokens: usize) -> Self {
        Self {
            bytes,
            pos: 0,
            tokens_emitted: 0,
            max_tokens,
        }
    }

    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x00 | 0x0C) {
                self.pos += 1;
            } else if b == b'%' {
                self.pos += 1;
                while self.pos < self.bytes.len() && !matches!(self.bytes[self.pos], b'\r' | b'\n')
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn next_token(&mut self) -> Result<Option<EncToken>, Decline> {
        self.skip_ws_and_comments();
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        self.tokens_emitted += 1;
        if self.tokens_emitted > self.max_tokens {
            return Err(Decline::BudgetExceeded);
        }
        let b = self.bytes[self.pos];
        match b {
            b'<' => {
                if self.bytes.get(self.pos + 1) == Some(&b'<') {
                    self.pos += 2;
                    return Ok(Some(EncToken::Other));
                }
                self.pos += 1;
                let mut nibbles = Vec::new();
                while self.pos < self.bytes.len() {
                    let c = self.bytes[self.pos];
                    self.pos += 1;
                    if c == b'>' {
                        if nibbles.is_empty() || !nibbles.len().is_multiple_of(2) {
                            return Err(Decline::UnsupportedEncoding);
                        }
                        let mut out = Vec::with_capacity(nibbles.len() / 2);
                        for pair in nibbles.chunks_exact(2) {
                            out.push((pair[0] << 4) | pair[1]);
                        }
                        return Ok(Some(EncToken::Hex(out)));
                    }
                    if matches!(c, b' ' | b'\t' | b'\r' | b'\n' | 0x00 | 0x0C) {
                        continue;
                    }
                    let digit = match c {
                        b'0'..=b'9' => c - b'0',
                        b'a'..=b'f' => c - b'a' + 10,
                        b'A'..=b'F' => c - b'A' + 10,
                        _ => return Err(Decline::UnsupportedEncoding),
                    };
                    nibbles.push(digit);
                }
                Err(Decline::UnsupportedEncoding)
            }
            b'>' => {
                if self.bytes.get(self.pos + 1) == Some(&b'>') {
                    self.pos += 2;
                    Ok(Some(EncToken::Other))
                } else {
                    Err(Decline::UnsupportedEncoding)
                }
            }
            b'[' | b']' => {
                self.pos += 1;
                Ok(Some(EncToken::Other))
            }
            b'(' => {
                self.pos += 1;
                let mut depth = 1usize;
                while self.pos < self.bytes.len() && depth > 0 {
                    match self.bytes[self.pos] {
                        b'\\' => self.pos = (self.pos + 2).min(self.bytes.len()),
                        b'(' => {
                            depth += 1;
                            self.pos += 1;
                        }
                        b')' => {
                            depth -= 1;
                            self.pos += 1;
                        }
                        _ => self.pos += 1,
                    }
                }
                if depth != 0 {
                    return Err(Decline::UnsupportedEncoding);
                }
                Ok(Some(EncToken::Other))
            }
            b'/' => {
                self.pos += 1;
                let start = self.pos;
                while self.pos < self.bytes.len() && !is_delim(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                Ok(Some(EncToken::Name(self.bytes[start..self.pos].to_vec())))
            }
            _ => {
                let start = self.pos;
                while self.pos < self.bytes.len() && !is_delim(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                if self.pos == start {
                    return Err(Decline::UnsupportedEncoding);
                }
                Ok(Some(EncToken::Word(self.bytes[start..self.pos].to_vec())))
            }
        }
    }
}

fn is_delim(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t'
            | b'\r'
            | b'\n'
            | 0x00
            | 0x0C
            | b'<'
            | b'>'
            | b'['
            | b']'
            | b'('
            | b')'
            | b'/'
            | b'%'
    )
}

fn parse_u16_word(word: &[u8]) -> Result<u16, Decline> {
    let s = std::str::from_utf8(word).map_err(|_| Decline::UnsupportedEncoding)?;
    s.parse::<u16>().map_err(|_| Decline::UnsupportedEncoding)
}

fn hex_to_code(bytes: &[u8]) -> Result<(u8, u16), Decline> {
    match bytes {
        [b] => Ok((1, u16::from(*b))),
        [hi, lo] => Ok((2, u16::from_be_bytes([*hi, *lo]))),
        _ => Err(Decline::UnsupportedEncoding),
    }
}

fn insert_disjoint_cid_range(
    ranges: &mut Vec<LinearCidRange>,
    incoming: LinearCidRange,
    max_segments: usize,
) -> Result<(), Decline> {
    let start = ranges.partition_point(|r| r.hi < incoming.lo);
    if start == ranges.len() || ranges[start].lo > incoming.hi {
        if ranges.len() >= max_segments {
            return Err(Decline::BudgetExceeded);
        }
        ranges.insert(start, incoming);
        return Ok(());
    }

    let mut end = start;
    while end < ranges.len() && ranges[end].lo <= incoming.hi {
        end += 1;
    }

    let mut replacement = Vec::with_capacity(3);
    let first = &ranges[start];
    if first.lo < incoming.lo {
        replacement.push(LinearCidRange {
            seq: first.seq,
            lo: first.lo,
            hi: incoming.lo - 1,
            dst_cid: first.dst_cid,
        });
    }

    let last = &ranges[end - 1];
    let right_remnant = if last.hi > incoming.hi {
        let new_lo = incoming.hi + 1;
        let shift = new_lo - last.lo;
        let new_dst = last
            .dst_cid
            .checked_add(shift)
            .ok_or(Decline::UnsupportedEncoding)?;
        Some(LinearCidRange {
            seq: last.seq,
            lo: new_lo,
            hi: last.hi,
            dst_cid: new_dst,
        })
    } else {
        None
    };

    replacement.push(incoming);
    if let Some(right) = right_remnant {
        replacement.push(right);
    }

    let new_len = ranges.len() - (end - start) + replacement.len();
    if new_len > max_segments {
        return Err(Decline::BudgetExceeded);
    }
    ranges.splice(start..end, replacement);
    Ok(())
}

fn parse_encoding_cmap_bytes(
    bytes: &[u8],
    dict_wmode: Option<u8>,
) -> Result<Type0EncodingCMap, Decline> {
    let mut lexer = EncLexer::new(bytes, MAX_CMAP_TOKENS);
    let mut body_wmode: Option<u8> = None;
    let mut codespace_1: Vec<(u8, u8)> = Vec::new();
    let mut codespace_2: Vec<([u8; 2], [u8; 2])> = Vec::new();
    let mut singles: HashMap<u16, (u32, u16)> = HashMap::new();
    let mut ranges: Vec<LinearCidRange> = Vec::new();
    let mut seen_code_len: Option<u8> = None;
    let mut use_identity = false;
    let mut prev_name: Option<Vec<u8>> = None;
    let mut seq: u32 = 0;
    let mut entry_count: usize = 0;
    let mut range_count: usize = 0;
    let max_segments = MAX_CMAP_RANGES.saturating_mul(2).max(1);

    while let Some(token) = lexer.next_token()? {
        match token {
            EncToken::Name(name) => {
                if name == b"WMode" {
                    let Some(EncToken::Word(val_word)) = lexer.next_token()? else {
                        return Err(Decline::UnsupportedEncoding);
                    };
                    let wmode = match val_word.as_slice() {
                        b"0" => 0u8,
                        b"1" => 1u8,
                        _ => return Err(Decline::UnsupportedEncoding),
                    };
                    body_wmode = Some(wmode);
                    prev_name = None;
                } else {
                    prev_name = Some(name);
                }
            }
            EncToken::Word(word) => {
                match word.as_slice() {
                    b"endcmap" => break,
                    b"usecmap" => match prev_name.as_deref() {
                        Some(b"Identity-H" | b"Identity-V") => {
                            use_identity = true;
                        }
                        _ => return Err(Decline::UnsupportedEncoding),
                    },
                    b"beginbfchar" | b"beginbfrange" => {
                        return Err(Decline::UnsupportedEncoding);
                    }
                    b"begincodespacerange" => loop {
                        let first = lexer.next_token()?.ok_or(Decline::UnsupportedEncoding)?;
                        if matches!(&first, EncToken::Word(w) if w == b"endcodespacerange") {
                            break;
                        }
                        let EncToken::Hex(lo) = first else {
                            return Err(Decline::UnsupportedEncoding);
                        };
                        let Some(EncToken::Hex(hi)) = lexer.next_token()? else {
                            return Err(Decline::UnsupportedEncoding);
                        };
                        if lo.len() != hi.len() {
                            return Err(Decline::UnsupportedEncoding);
                        }
                        if codespace_1.len() + codespace_2.len() >= MAX_CODESPACE_RANGES {
                            return Err(Decline::BudgetExceeded);
                        }
                        match (lo.as_slice(), hi.as_slice()) {
                            ([lo0], [hi0]) => {
                                if lo0 > hi0 {
                                    return Err(Decline::UnsupportedEncoding);
                                }
                                codespace_1.push((*lo0, *hi0));
                            }
                            ([lo0, lo1], [hi0, hi1]) => {
                                if lo0 > hi0 || lo1 > hi1 {
                                    return Err(Decline::UnsupportedEncoding);
                                }
                                codespace_2.push(([*lo0, *lo1], [*hi0, *hi1]));
                            }
                            _ => return Err(Decline::UnsupportedEncoding),
                        }
                    },
                    b"begincidchar" => loop {
                        let first = lexer.next_token()?.ok_or(Decline::UnsupportedEncoding)?;
                        if matches!(&first, EncToken::Word(w) if w == b"endcidchar") {
                            break;
                        }
                        let EncToken::Hex(src) = first else {
                            return Err(Decline::UnsupportedEncoding);
                        };
                        let Some(EncToken::Word(cid_word)) = lexer.next_token()? else {
                            return Err(Decline::UnsupportedEncoding);
                        };
                        entry_count += 1;
                        if entry_count > MAX_CMAP_ENTRIES {
                            return Err(Decline::BudgetExceeded);
                        }
                        let (len, code) = hex_to_code(&src)?;
                        if seen_code_len.is_some_and(|prev| prev != len) {
                            return Err(Decline::UnsupportedEncoding);
                        }
                        seen_code_len = Some(len);
                        let cid = parse_u16_word(&cid_word)?;
                        seq = seq.saturating_add(1);
                        singles.insert(code, (seq, cid));
                    },
                    b"begincidrange" => loop {
                        let first = lexer.next_token()?.ok_or(Decline::UnsupportedEncoding)?;
                        if matches!(&first, EncToken::Word(w) if w == b"endcidrange") {
                            break;
                        }
                        let EncToken::Hex(lo_bytes) = first else {
                            return Err(Decline::UnsupportedEncoding);
                        };
                        let Some(EncToken::Hex(hi_bytes)) = lexer.next_token()? else {
                            return Err(Decline::UnsupportedEncoding);
                        };
                        let Some(EncToken::Word(cid_word)) = lexer.next_token()? else {
                            return Err(Decline::UnsupportedEncoding);
                        };
                        if lo_bytes.len() != hi_bytes.len() {
                            return Err(Decline::UnsupportedEncoding);
                        }
                        entry_count += 1;
                        range_count += 1;
                        if entry_count > MAX_CMAP_ENTRIES || range_count > MAX_CMAP_RANGES {
                            return Err(Decline::BudgetExceeded);
                        }
                        let (len, lo) = hex_to_code(&lo_bytes)?;
                        let (_, hi) = hex_to_code(&hi_bytes)?;
                        if lo > hi {
                            return Err(Decline::UnsupportedEncoding);
                        }
                        if seen_code_len.is_some_and(|prev| prev != len) {
                            return Err(Decline::UnsupportedEncoding);
                        }
                        seen_code_len = Some(len);
                        let dst_cid = parse_u16_word(&cid_word)?;
                        if dst_cid.checked_add(hi - lo).is_none() {
                            return Err(Decline::UnsupportedEncoding);
                        }
                        seq = seq.saturating_add(1);
                        insert_disjoint_cid_range(
                            &mut ranges,
                            LinearCidRange {
                                seq,
                                lo,
                                hi,
                                dst_cid,
                            },
                            max_segments,
                        )?;
                    },
                    b"beginnotdefchar" => loop {
                        let tok = lexer.next_token()?.ok_or(Decline::UnsupportedEncoding)?;
                        if matches!(&tok, EncToken::Word(w) if w == b"endnotdefchar") {
                            break;
                        }
                    },
                    b"beginnotdefrange" => loop {
                        let tok = lexer.next_token()?.ok_or(Decline::UnsupportedEncoding)?;
                        if matches!(&tok, EncToken::Word(w) if w == b"endnotdefrange") {
                            break;
                        }
                    },
                    _ => {}
                }
                prev_name = None;
            }
            EncToken::Hex(_) | EncToken::Other => {
                prev_name = None;
            }
        }
    }

    let effective_wmode = body_wmode.unwrap_or(0);
    if dict_wmode.is_some_and(|d| d != effective_wmode) {
        return Err(Decline::UnsupportedEncoding);
    }

    if codespace_1.is_empty() && codespace_2.is_empty() {
        if use_identity {
            codespace_2.push(([0x00, 0x00], [0xFF, 0xFF]));
        } else {
            return Err(Decline::UnsupportedEncoding);
        }
    }

    // Require uniform 1-byte or 2-byte codespace so `/ToUnicode` (uniform
    // `expected_code_len`) matches character-code boundaries unambiguously.
    let code_len = match (!codespace_1.is_empty(), !codespace_2.is_empty()) {
        (true, false) => 1u8,
        (false, true) => 2u8,
        _ => return Err(Decline::UnsupportedEncoding),
    };
    if seen_code_len.is_some_and(|len| len != code_len) {
        return Err(Decline::UnsupportedEncoding);
    }
    if use_identity && code_len != 2 {
        return Err(Decline::UnsupportedEncoding);
    }

    Ok(Type0EncodingCMap::Stream {
        vertical: effective_wmode == 1,
        code_len,
        codespace_1,
        codespace_2,
        singles,
        ranges,
        use_identity,
    })
}
