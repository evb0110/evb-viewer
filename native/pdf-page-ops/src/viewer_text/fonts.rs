//! Font metrics, simple encodings (via `lopdf` built-in tables + AGL + Symbol),
//! `/ToUnicode` CMap loading, and style inference for `viewer_text`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

use lopdf::{dictionary, Dictionary, Document, Encoding, Object, ObjectId};

use super::cjk_cmap::{
    is_predefined_cjk_encoding_name, is_standard_latin_cid_override_name,
    parse_cid_system_info_collection, AdobeCjkCollection,
};
use super::cmap::{parse_to_unicode_cmap, ToUnicodeCMap};
use super::pdf_helpers::{
    read_and_decode_stream, resolve_array, resolve_dict, resolve_name, resolve_number,
    resolve_object, Matrix2D,
};
use super::vertical::{load_type0_cmap_font, Type0CMapFont};
use super::{Decline, PdfTextStyle, MAX_CMAP_BYTES, MAX_DIFFERENCES_LEN, MAX_FONTS};
use crate::{ByteSource, FontMetrics, SourcePdf};

/// PDF.js `SymbolSetEncoding` resolved through `GlyphsUnicode` (`0x0000` = unmapped).
#[rustfmt::skip]
const SYMBOL_SET_UNICODE: [u16; 256] = [
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0020, 0x0021, 0x2200, 0x0023, 0x2203, 0x0025, 0x0026, 0x220B,
    0x0028, 0x0029, 0x2217, 0x002B, 0x002C, 0x2212, 0x002E, 0x002F,
    0x0030, 0x0031, 0x0032, 0x0033, 0x0034, 0x0035, 0x0036, 0x0037,
    0x0038, 0x0039, 0x003A, 0x003B, 0x003C, 0x003D, 0x003E, 0x003F,
    0x2245, 0x0391, 0x0392, 0x03A7, 0x2206, 0x0395, 0x03A6, 0x0393,
    0x0397, 0x0399, 0x03D1, 0x039A, 0x039B, 0x039C, 0x039D, 0x039F,
    0x03A0, 0x0398, 0x03A1, 0x03A3, 0x03A4, 0x03A5, 0x03C2, 0x2126,
    0x039E, 0x03A8, 0x0396, 0x005B, 0x2234, 0x005D, 0x22A5, 0x005F,
    0xF8E5, 0x03B1, 0x03B2, 0x03C7, 0x03B4, 0x03B5, 0x03C6, 0x03B3,
    0x03B7, 0x03B9, 0x03D5, 0x03BA, 0x03BB, 0x00B5, 0x03BD, 0x03BF,
    0x03C0, 0x03B8, 0x03C1, 0x03C3, 0x03C4, 0x03C5, 0x03D6, 0x03C9,
    0x03BE, 0x03C8, 0x03B6, 0x007B, 0x007C, 0x007D, 0x223C, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x20AC, 0x03D2, 0x2032, 0x2264, 0x2044, 0x221E, 0x0192, 0x2663,
    0x2666, 0x2665, 0x2660, 0x2194, 0x2190, 0x2191, 0x2192, 0x2193,
    0x00B0, 0x00B1, 0x2033, 0x2265, 0x00D7, 0x221D, 0x2202, 0x2022,
    0x00F7, 0x2260, 0x2261, 0x2248, 0x2026, 0xF8E6, 0xF8E7, 0x21B5,
    0x2135, 0x2111, 0x211C, 0x2118, 0x2297, 0x2295, 0x2205, 0x2229,
    0x222A, 0x2283, 0x2287, 0x2284, 0x2282, 0x2286, 0x2208, 0x2209,
    0x2220, 0x2207, 0xF6DA, 0xF6D9, 0xF6DB, 0x220F, 0x221A, 0x22C5,
    0x00AC, 0x2227, 0x2228, 0x21D4, 0x21D0, 0x21D1, 0x21D2, 0x21D3,
    0x25CA, 0x2329, 0xF8E8, 0xF8E9, 0xF8EA, 0x2211, 0xF8EB, 0xF8EC,
    0xF8ED, 0xF8EE, 0xF8EF, 0xF8F0, 0xF8F1, 0xF8F2, 0xF8F3, 0xF8F4,
    0x0000, 0x232A, 0x222B, 0x2320, 0xF8F5, 0x2321, 0xF8F6, 0xF8F7,
    0xF8F8, 0xF8F9, 0xF8FA, 0xF8FB, 0xF8FC, 0xF8FD, 0xF8FE, 0x0000,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseSimpleEncoding {
    WinAnsi,
    MacRoman,
    Standard,
    MacExpert,
    Symbol,
}

impl BaseSimpleEncoding {
    fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"WinAnsiEncoding" => Some(Self::WinAnsi),
            b"MacRomanEncoding" => Some(Self::MacRoman),
            b"StandardEncoding" => Some(Self::Standard),
            b"MacExpertEncoding" => Some(Self::MacExpert),
            b"SymbolEncoding" | b"SymbolSetEncoding" => Some(Self::Symbol),
            _ => None,
        }
    }

    fn pdf_name(self) -> &'static [u8] {
        match self {
            Self::WinAnsi => b"WinAnsiEncoding",
            Self::MacRoman => b"MacRomanEncoding",
            Self::Standard => b"StandardEncoding",
            Self::MacExpert => b"MacExpertEncoding",
            Self::Symbol => b"SymbolSetEncoding",
        }
    }

    /// Decodes a single byte using `lopdf`'s built-in encoding tables (cached
    /// once per process to avoid copying 256-entry tables) or `SYMBOL_SET_UNICODE`.
    fn decode_byte(self, code: u8) -> Option<char> {
        static WIN_ANSI: OnceLock<[Option<char>; 256]> = OnceLock::new();
        static MAC_ROMAN: OnceLock<[Option<char>; 256]> = OnceLock::new();
        static STANDARD: OnceLock<[Option<char>; 256]> = OnceLock::new();
        static MAC_EXPERT: OnceLock<[Option<char>; 256]> = OnceLock::new();

        if self == Self::Symbol {
            let cp = SYMBOL_SET_UNICODE[usize::from(code)];
            return (cp != 0).then(|| char::from_u32(u32::from(cp))).flatten();
        }

        let table = match self {
            Self::WinAnsi => WIN_ANSI.get_or_init(|| build_base_table(self.pdf_name())),
            Self::MacRoman => MAC_ROMAN.get_or_init(|| build_base_table(self.pdf_name())),
            Self::Standard => STANDARD.get_or_init(|| build_base_table(self.pdf_name())),
            Self::MacExpert => MAC_EXPERT.get_or_init(|| build_base_table(self.pdf_name())),
            Self::Symbol => unreachable!(),
        };
        table[usize::from(code)]
    }
}

fn empty_document() -> &'static Document {
    static EMPTY_DOC: OnceLock<Document> = OnceLock::new();
    EMPTY_DOC.get_or_init(Document::new)
}

fn build_base_table(encoding_name: &[u8]) -> [Option<char>; 256] {
    let font_dict = dictionary! {
        "Type" => "Font",
        "Encoding" => Object::Name(encoding_name.to_vec()),
    };
    let mut table = [None; 256];
    let Ok(encoding) = font_dict.get_font_encoding_with_limit(empty_document(), 0) else {
        return table;
    };
    for code in 0..=u8::MAX {
        if let Ok(text) = encoding.bytes_to_string(&[code]) {
            let mut chars = text.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                table[usize::from(code)] = Some(ch);
            }
        }
    }
    table
}

/// Resolves an Adobe Glyph List (AGL / AGLFN) glyph name used in `/Differences`,
/// combining PDF.js symbol/math overrides with `lopdf`'s built-in 4,495-entry AGL table.
pub(super) fn resolve_glyph_name(raw_name: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(raw_name).ok()?;
    if name.is_empty() || name == ".notdef" || name.starts_with('.') {
        return None;
    }
    // Strip variant suffix after the first '.' per AGLFN specification.
    let base = name.split('.').next().unwrap_or(name);
    if base.is_empty() {
        return None;
    }
    if base.contains('_') {
        let mut combined = String::new();
        for part in base.split('_') {
            combined.push_str(&resolve_single_glyph_component(part)?);
        }
        return (!combined.is_empty()).then_some(combined);
    }
    resolve_single_glyph_component(base)
}

/// Resolves a `/Differences` glyph name at `code`, additionally accepting
/// PDF.js identity-difference names (`Gxx`, `gxxxx`, `Cnnn`, `cnnn`) ONLY when
/// the encoded integer matches `code` and `base` has a valid mapping for `code`.
fn resolve_glyph_name_for_code(
    raw_name: &[u8],
    code: u8,
    base: Option<BaseSimpleEncoding>,
) -> Option<String> {
    if let Some(resolved) = resolve_glyph_name(raw_name) {
        return Some(resolved);
    }
    let base_ch = base.and_then(|b| b.decode_byte(code))?;
    let name = std::str::from_utf8(raw_name).ok()?;
    let parsed = parse_identity_difference_code(name)?;
    (parsed == u32::from(code)).then(|| base_ch.to_string())
}

fn parse_identity_difference_code(name: &str) -> Option<u32> {
    let bytes = name.as_bytes();
    match bytes.first().copied()? {
        b'G' if bytes.len() == 3 => u32::from_str_radix(&name[1..], 16).ok(),
        b'g' if bytes.len() == 5 => u32::from_str_radix(&name[1..], 16).ok(),
        b'C' | b'c' if (3..=4).contains(&bytes.len()) => name[1..].parse::<u32>().ok(),
        _ => None,
    }
}

/// Exact PDF.js `GlyphsUnicode` entries missing from or differing in `lopdf`'s AGL table.
fn lookup_pdfjs_glyph_override(name: &str) -> Option<char> {
    Some(match name {
        "nbspace" | "nonbreakingspace" => '\u{00A0}',
        "sfthyphen" | "softhyphen" => '\u{00AD}',
        "phi1" => '\u{03D5}',
        "planckover2pi" | "planckover2pi1" => '\u{210F}',
        "angbracketleftbig" | "angbracketleftBig" | "angbracketleftbigg" | "angbracketleftBigg" => {
            '\u{2329}'
        }
        "angbracketrightbig"
        | "angbracketrightBig"
        | "angbracketrightbigg"
        | "angbracketrightBigg" => '\u{232A}',
        "arrowhookleft" => '\u{21AA}',
        "arrowhookright" => '\u{21A9}',
        "bracehtipdownleft" | "bracehtipdownright" => '\u{FE37}',
        "bracehtipupleft" | "bracehtipupright" => '\u{FE38}',
        "hatwidest" => '\u{0302}',
        "intercal" => '\u{1D40}',
        "radicaltp" | "radicalvertex" => '\u{221A}',
        "tildewidest" | "tildewide" | "tildewider" => '\u{02DC}',
        "vextenddouble" => '\u{2225}',
        "vextendsingle" => '\u{2223}',
        "diamond" => '\u{2666}',
        "heart" => '\u{2665}',
        "bardbl" => '\u{2016}',
        "circlecopyrt" => '\u{00A9}',
        "angbracketleft" => '\u{3008}',
        "angbracketright" => '\u{3009}',
        "backslashbig" | "backslashBig" | "backslashbigg" | "backslashBigg" => '\u{2216}',
        "slashbig" | "slashBig" | "slashbigg" | "slashBigg" => '\u{002F}',
        "logicalanddisplay" | "logicalandtext" => '\u{2227}',
        "logicalordisplay" | "logicalortext" => '\u{2228}',
        _ => return None,
    })
}

fn resolve_single_glyph_component(name: &str) -> Option<String> {
    if let Some(ch) = lookup_pdfjs_glyph_override(name) {
        return Some(ch.to_string());
    }
    if let Some(ch) = lookup_lopdf_agl_glyph(name) {
        return Some(ch.to_string());
    }
    if let Some(hex) = name.strip_prefix("uni") {
        if !hex.is_empty()
            && hex.len() % 4 == 0
            && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
        {
            let mut units = Vec::with_capacity(hex.len() / 4);
            for chunk in hex.as_bytes().chunks_exact(4) {
                let s = std::str::from_utf8(chunk).ok()?;
                units.push(u16::from_str_radix(s, 16).ok()?);
            }
            let decoded: Option<String> = char::decode_utf16(units).map(Result::ok).collect();
            return decoded.filter(|s| !s.is_empty());
        }
    }
    if let Some(hex) = name.strip_prefix('u') {
        if (4..=6).contains(&hex.len())
            && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
        {
            let cp = u32::from_str_radix(hex, 16).ok()?;
            return char::from_u32(cp).map(|c| c.to_string());
        }
    }
    None
}

fn lookup_lopdf_agl_glyph(name: &str) -> Option<char> {
    let font_dict = dictionary! {
        "Type" => "Font",
        "Encoding" => dictionary! {
            "BaseEncoding" => "StandardEncoding",
            "Differences" => vec![Object::Integer(0), Object::Name(name.as_bytes().to_vec())],
        },
    };
    let encoding = font_dict
        .get_font_encoding_with_limit(empty_document(), 0)
        .ok()?;
    // `lopdf` falls back to StandardEncoding when a glyph name is unknown, so
    // only an `Encoding::Differences` result proves the name matched the AGL table.
    if !matches!(encoding, Encoding::Differences(_)) {
        return None;
    }
    let decoded = encoding.bytes_to_string(&[0]).ok()?;
    let mut chars = decoded.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Some(ch),
        _ => None,
    }
}

#[derive(Clone, Debug)]
enum SimpleCodeTable {
    None,
    PrintableAscii,
    Base(BaseSimpleEncoding),
    Custom {
        base: Option<BaseSimpleEncoding>,
        differences: HashMap<u8, Option<String>>,
    },
}

impl SimpleCodeTable {
    fn decode(&self, code: u8) -> Option<Cow<'_, str>> {
        match self {
            Self::None => None,
            Self::PrintableAscii => (0x20..=0x7E)
                .contains(&code)
                .then(|| Cow::Owned(char::from(code).to_string())),
            Self::Base(base) => base.decode_byte(code).map(|c| Cow::Owned(c.to_string())),
            Self::Custom { base, differences } => {
                if let Some(mapped) = differences.get(&code) {
                    return mapped.as_deref().map(Cow::Borrowed);
                }
                base.and_then(|b| b.decode_byte(code))
                    .map(|c| Cow::Owned(c.to_string()))
            }
        }
    }
}

enum FontUnicode {
    Simple {
        encoding: SimpleCodeTable,
        to_unicode: Option<ToUnicodeCMap>,
    },
    Type0ToUnicode {
        to_unicode: ToUnicodeCMap,
    },
    Type0CidUcs2 {
        collection: AdobeCjkCollection,
    },
}

const STANDARD_FONT_MATRIX_SCALE: f64 = 0.001;

struct Type3FontMetrics {
    first_char: u8,
    widths: Vec<f64>,
    missing_width: f64,
    font_matrix_x: f64,
    font_matrix_y: f64,
    /// Glyph-space height (`ury - lly`) from `/FontBBox`, only set when
    /// `/FontMatrix` differs from `[0.001 0 0 0.001 0 0]`.
    non_standard_bbox_height: Option<f64>,
}

impl Type3FontMetrics {
    fn width(&self, code: u8) -> f64 {
        code.checked_sub(self.first_char)
            .and_then(|idx| self.widths.get(usize::from(idx)))
            .copied()
            .unwrap_or(self.missing_width)
    }

    fn advance_scale(&self, font_size: f64) -> Result<f64, Decline> {
        let scale = self.font_matrix_x * font_size;
        if !scale.is_finite() {
            return Err(Decline::SingularOrNonFiniteTransform);
        }
        Ok(scale)
    }

    fn text_height_scale(&self, font_size: f64) -> Result<f64, Decline> {
        // Matches PDF.js `getCurrentTextTransform`: for Type3 fonts with a
        // non-standard `/FontMatrix` and `fontSize <= 1`, scale `tsm.d` by
        // `(bbox.ury - bbox.lly) * FontMatrix[3]`.
        if font_size <= 1.0 {
            if let Some(bbox_height) = self.non_standard_bbox_height {
                let scaled = font_size * (bbox_height * self.font_matrix_y);
                if !scaled.is_finite() {
                    return Err(Decline::SingularOrNonFiniteTransform);
                }
                return Ok(scaled);
            }
        }
        Ok(font_size)
    }
}

enum ResolvedFontMetrics {
    Standard(FontMetrics),
    Type0CMap(Type0CMapFont),
    Type3(Type3FontMetrics),
}

pub(super) struct ResolvedFont {
    pub(super) style_name: String,
    pub(super) base_name: String,
    pub(super) style: PdfTextStyle,
    metrics: ResolvedFontMetrics,
    unicode: FontUnicode,
}

impl ResolvedFont {
    pub(super) fn is_vertical(&self) -> bool {
        self.style.vertical
    }

    pub(super) fn word_spacing_applies(&self, code: u32) -> bool {
        match &self.metrics {
            ResolvedFontMetrics::Standard(metrics) => {
                u16::try_from(code).is_ok_and(|c| metrics.word_spacing_applies(c))
            }
            ResolvedFontMetrics::Type0CMap(cmap_font) => cmap_font.word_spacing_applies(code),
            ResolvedFontMetrics::Type3(_) => code == 32,
        }
    }

    pub(super) fn advance_scale(&self, font_size: f64) -> Result<f64, Decline> {
        match &self.metrics {
            ResolvedFontMetrics::Standard(_) | ResolvedFontMetrics::Type0CMap(_) => {
                let scale = font_size / 1000.0;
                if !scale.is_finite() {
                    return Err(Decline::SingularOrNonFiniteTransform);
                }
                Ok(scale)
            }
            ResolvedFontMetrics::Type3(metrics) => metrics.advance_scale(font_size),
        }
    }

    pub(super) fn text_height_scale(&self, font_size: f64) -> Result<f64, Decline> {
        match &self.metrics {
            ResolvedFontMetrics::Standard(_) | ResolvedFontMetrics::Type0CMap(_) => Ok(font_size),
            ResolvedFontMetrics::Type3(metrics) => metrics.text_height_scale(font_size),
        }
    }

    /// Decodes a raw PDF show-string into `(char_code, advance, unicode_text)`,
    /// reusing `FontMetrics::{glyphs, width}` (or `Type0CMapFont::decode_glyphs`
    /// for vertical / embedded-CMap / predefined-CJK `Type0` fonts) and enforcing
    /// the page glyph budget.
    pub(super) fn decode_codes(
        &self,
        bytes: &[u8],
        glyphs_left: &mut usize,
    ) -> Result<Vec<(u32, f64, String)>, Decline> {
        let measured = self.measure_glyphs(bytes, glyphs_left)?;
        let mut out = Vec::with_capacity(measured.len());
        for (code, cid, advance) in measured {
            let text = match &self.unicode {
                FontUnicode::Simple {
                    encoding,
                    to_unicode,
                } => {
                    let fallback = || u8::try_from(code).ok().and_then(|b| encoding.decode(b));
                    match to_unicode {
                        Some(cmap) => cmap.lookup_or_else(code, fallback),
                        None => fallback(),
                    }
                    .ok_or(Decline::UnmappedCharacterCode)?
                    .into_owned()
                }
                FontUnicode::Type0ToUnicode { to_unicode } => to_unicode
                    .lookup(code)
                    .ok_or(Decline::UnmappedCharacterCode)?
                    .into_owned(),
                FontUnicode::Type0CidUcs2 { collection } => collection
                    .lookup_unicode(cid)
                    .ok_or(Decline::UnmappedCharacterCode)?,
            };
            out.push((code, advance, text));
        }
        Ok(out)
    }

    /// Measures glyph advances only (used inside `/ActualText` where Unicode comes
    /// from the replacement string, while still validating code boundaries and metrics).
    pub(super) fn measure_codes_for_actual_text(
        &self,
        bytes: &[u8],
        glyphs_left: &mut usize,
    ) -> Result<Vec<(u32, f64)>, Decline> {
        Ok(self
            .measure_glyphs(bytes, glyphs_left)?
            .into_iter()
            .map(|(code, _cid, advance)| (code, advance))
            .collect())
    }

    fn measure_glyphs(
        &self,
        bytes: &[u8],
        glyphs_left: &mut usize,
    ) -> Result<Vec<(u32, u16, f64)>, Decline> {
        match &self.metrics {
            ResolvedFontMetrics::Standard(metrics) => {
                let glyphs = metrics
                    .glyphs(bytes)
                    .map_err(|_| Decline::MalformedOperator)?;
                *glyphs_left = glyphs_left
                    .checked_sub(glyphs.len())
                    .ok_or(Decline::BudgetExceeded)?;
                let mut out = Vec::with_capacity(glyphs.len());
                for (code, _) in glyphs {
                    let width = metrics
                        .width(code)
                        .map_err(|_| Decline::UnsupportedFontMetrics)?;
                    out.push((u32::from(code), code, width));
                }
                Ok(out)
            }
            ResolvedFontMetrics::Type0CMap(cmap_font) => {
                cmap_font.decode_glyphs(bytes, glyphs_left)
            }
            ResolvedFontMetrics::Type3(metrics) => {
                *glyphs_left = glyphs_left
                    .checked_sub(bytes.len())
                    .ok_or(Decline::BudgetExceeded)?;
                let mut out = Vec::with_capacity(bytes.len());
                for &code in bytes {
                    out.push((u32::from(code), u16::from(code), metrics.width(code)));
                }
                Ok(out)
            }
        }
    }
}

pub(super) struct FontCache {
    by_id: HashMap<ObjectId, Rc<ResolvedFont>>,
    inline_count: usize,
    remaining_cmap_bytes: usize,
}

impl FontCache {
    pub(super) fn new(max_total_cmap_bytes: usize) -> Self {
        Self {
            by_id: HashMap::new(),
            inline_count: 0,
            remaining_cmap_bytes: max_total_cmap_bytes,
        }
    }

    pub(super) fn resolve<S: ByteSource>(
        &mut self,
        pdf: &SourcePdf<S>,
        font_obj: &Object,
    ) -> Result<Rc<ResolvedFont>, Decline> {
        let (obj_id, _) =
            resolve_object(&pdf.document, font_obj).ok_or(Decline::UnsupportedFont)?;
        if let Some(id) = obj_id {
            if let Some(cached) = self.by_id.get(&id) {
                return Ok(Rc::clone(cached));
            }
            if self.by_id.len() + self.inline_count >= MAX_FONTS {
                return Err(Decline::BudgetExceeded);
            }
            let style_name = format!("f_{}_{}", id.0, id.1);
            let resolved =
                resolve_font_uncached(pdf, font_obj, style_name, &mut self.remaining_cmap_bytes)?;
            self.by_id.insert(id, Rc::clone(&resolved));
            return Ok(resolved);
        }
        if self.by_id.len() + self.inline_count >= MAX_FONTS {
            return Err(Decline::BudgetExceeded);
        }
        self.inline_count += 1;
        let style_name = format!("f_inline_{}", self.inline_count);
        resolve_font_uncached(pdf, font_obj, style_name, &mut self.remaining_cmap_bytes)
    }
}

fn strip_subset_prefix(base_font: &[u8]) -> &[u8] {
    if base_font.len() > 7
        && base_font[6] == b'+'
        && base_font[..6].iter().all(u8::is_ascii_uppercase)
    {
        &base_font[7..]
    } else {
        base_font
    }
}

fn is_symbol_font_name(base_font: &[u8]) -> bool {
    let Ok(name) = std::str::from_utf8(strip_subset_prefix(base_font)) else {
        return false;
    };
    name.eq_ignore_ascii_case("Symbol")
        || name.eq_ignore_ascii_case("SymbolMT")
        || name.starts_with("Symbol,")
        || name.starts_with("Symbol-")
}

/// Non-Latin symbolic font names (without `/ToUnicode`) whose character codes
/// must never fall back to Latin `StandardEncoding` / `WinAnsiEncoding`.
fn is_other_symbolic_font_name(base_font: &[u8]) -> bool {
    let Ok(name) = std::str::from_utf8(strip_subset_prefix(base_font)) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower.contains("dingbat")
        || lower.contains("wingding")
        || lower.contains("webding")
        || lower == "marlett"
        || lower.starts_with("mt-extra")
}

fn resolve_font_uncached<S: ByteSource>(
    pdf: &SourcePdf<S>,
    font_obj: &Object,
    style_name: String,
    remaining_cmap_bytes: &mut usize,
) -> Result<Rc<ResolvedFont>, Decline> {
    let document = &pdf.document;
    let (_, font_dict) = resolve_dict(document, font_obj).ok_or(Decline::UnsupportedFont)?;
    let subtype = font_dict
        .get(b"Subtype")
        .ok()
        .and_then(|v| resolve_name(document, v))
        .ok_or(Decline::UnsupportedFont)?;
    let base_font = font_dict
        .get(b"BaseFont")
        .ok()
        .and_then(|v| resolve_name(document, v))
        .unwrap_or(b"");
    let base_name = if base_font.is_empty() {
        style_name.clone()
    } else {
        String::from_utf8_lossy(base_font).into_owned()
    };

    match subtype {
        b"Type0" => {
            let raw_encoding = font_dict
                .get(b"Encoding")
                .map_err(|_| Decline::UnsupportedEncoding)?;
            let (encoding_id, encoding_obj) =
                resolve_object(document, raw_encoding).ok_or(Decline::UnsupportedEncoding)?;
            let is_identity_h = matches!(encoding_obj, Object::Name(name) if name == b"Identity-H");
            let is_identity_v = matches!(encoding_obj, Object::Name(name) if name == b"Identity-V");
            let is_supported_cmap = is_identity_v
                || matches!(
                    encoding_obj,
                    Object::Name(name) if is_predefined_cjk_encoding_name(name)
                )
                || matches!(encoding_obj, Object::Stream(_));
            if !is_identity_h && !is_supported_cmap {
                return Err(Decline::UnsupportedEncoding);
            }
            let descendants = font_dict
                .get(b"DescendantFonts")
                .ok()
                .and_then(|v| resolve_array(document, v))
                .ok_or(Decline::UnsupportedFont)?;
            if descendants.len() != 1 {
                return Err(Decline::UnsupportedFont);
            }
            let (_, descendant) =
                resolve_dict(document, &descendants[0]).ok_or(Decline::UnsupportedFont)?;
            let cid_subtype = descendant
                .get(b"Subtype")
                .ok()
                .and_then(|v| resolve_name(document, v));
            if !matches!(cid_subtype, Some(b"CIDFontType0" | b"CIDFontType2")) {
                return Err(Decline::UnsupportedFont);
            }
            let (metrics, vertical, code_len) = if is_identity_h {
                // Pre-validate /DW and /W types before calling `parse_font_metrics`
                // so malformed entries fail closed rather than falling back to defaults.
                if let Ok(raw_dw) = descendant.get(b"DW") {
                    let (_, resolved) =
                        resolve_object(document, raw_dw).ok_or(Decline::UnsupportedFontMetrics)?;
                    if !matches!(resolved, Object::Null)
                        && resolve_number(document, raw_dw).is_none()
                    {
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
                let standard = crate::parse_font_metrics(document, font_obj)
                    .map_err(|_| Decline::UnsupportedFontMetrics)?;
                (ResolvedFontMetrics::Standard(standard), false, 2u8)
            } else {
                let cmap_font = load_type0_cmap_font(
                    pdf,
                    descendant,
                    encoding_id,
                    encoding_obj,
                    remaining_cmap_bytes,
                )?;
                let vertical = cmap_font.is_vertical();
                let code_len = cmap_font.code_len();
                (
                    ResolvedFontMetrics::Type0CMap(cmap_font),
                    vertical,
                    code_len,
                )
            };
            let to_unicode = load_to_unicode(pdf, font_dict, code_len, remaining_cmap_bytes)?
                .filter(|cmap| !cmap.is_empty());
            let unicode = if let Some(to_unicode) = to_unicode {
                FontUnicode::Type0ToUnicode { to_unicode }
            } else {
                // Without /ToUnicode, allow deterministic CID -> UCS2 mapping ONLY
                // when the descendant CIDFont declares a standard Adobe CJK
                // collection (GB1, CNS1, Japan1, Korea1). Identity-H/V with
                // Adobe-Identity, missing, or custom CIDSystemInfo fails closed.
                let descendant_collection = parse_cid_system_info_collection(document, descendant)
                    .ok_or(Decline::UnsupportedEncoding)?;
                if let ResolvedFontMetrics::Type0CMap(ref cmap_font) = metrics {
                    if let Some(enc_collection) = cmap_font.predefined_collection() {
                        if enc_collection != descendant_collection {
                            return Err(Decline::UnsupportedEncoding);
                        }
                    }
                }
                if (is_identity_h || is_identity_v)
                    && cid_subtype == Some(b"CIDFontType2")
                    && is_standard_latin_cid_override_name(base_font)
                {
                    return Err(Decline::UnsupportedEncoding);
                }
                FontUnicode::Type0CidUcs2 {
                    collection: descendant_collection,
                }
            };
            let descriptor = descendant
                .get(b"FontDescriptor")
                .ok()
                .and_then(|v| resolve_dict(document, v))
                .map(|(_, d)| d);
            let style = infer_font_style(document, descriptor, base_font, vertical);
            Ok(Rc::new(ResolvedFont {
                style_name,
                base_name,
                style,
                metrics,
                unicode,
            }))
        }
        b"Type1" | b"TrueType" => {
            if let Ok(raw_widths) = font_dict.get(b"Widths") {
                let (_, resolved) =
                    resolve_object(document, raw_widths).ok_or(Decline::UnsupportedFontMetrics)?;
                match resolved {
                    Object::Null => {}
                    Object::Array(arr) if !arr.is_empty() && arr.len() <= 256 => {}
                    _ => return Err(Decline::UnsupportedFontMetrics),
                }
            }
            let metrics = crate::parse_font_metrics(document, font_obj)
                .map_err(|_| Decline::UnsupportedFontMetrics)?;
            let to_unicode = load_to_unicode(pdf, font_dict, 1, remaining_cmap_bytes)?
                .filter(|cmap| !cmap.is_empty());
            let descriptor = font_dict
                .get(b"FontDescriptor")
                .ok()
                .and_then(|v| resolve_dict(document, v))
                .map(|(_, d)| d);
            let encoding = parse_simple_encoding(
                document,
                font_dict,
                descriptor,
                base_font,
                subtype,
                to_unicode.as_ref(),
            )?;
            let style = infer_font_style(document, descriptor, base_font, false);
            Ok(Rc::new(ResolvedFont {
                style_name,
                base_name,
                style,
                metrics: ResolvedFontMetrics::Standard(metrics),
                unicode: FontUnicode::Simple {
                    encoding,
                    to_unicode,
                },
            }))
        }
        b"Type3" => resolve_type3_font(pdf, font_dict, style_name, remaining_cmap_bytes),
        _ => Err(Decline::UnsupportedFont),
    }
}

fn resolve_type3_font<S: ByteSource>(
    pdf: &SourcePdf<S>,
    font_dict: &Dictionary,
    style_name: String,
    remaining_cmap_bytes: &mut usize,
) -> Result<Rc<ResolvedFont>, Decline> {
    let document = &pdf.document;

    // ISO 32000-1 Table 112 requires `/CharProcs`. Never read or execute glyph
    // procedure streams; in sparse range-backed loads `pdf_source` intentionally
    // omits indirect `/CharProcs` targets, so validate the object type when
    // inline or already loaded and reject missing/non-dictionary entries.
    let raw_char_procs = font_dict
        .get(b"CharProcs")
        .map_err(|_| Decline::UnsupportedFont)?;
    match raw_char_procs {
        Object::Dictionary(_) => {}
        Object::Reference(_) => {
            if let Some((_, resolved)) = resolve_object(document, raw_char_procs) {
                if !matches!(resolved, Object::Dictionary(_)) {
                    return Err(Decline::UnsupportedFont);
                }
            }
        }
        _ => return Err(Decline::UnsupportedFont),
    }

    let descriptor = match font_dict.get(b"FontDescriptor") {
        Ok(raw) => {
            let (_, resolved) = resolve_object(document, raw).ok_or(Decline::UnsupportedFont)?;
            match resolved {
                Object::Null => None,
                Object::Dictionary(dict) => Some(dict),
                _ => return Err(Decline::UnsupportedFont),
            }
        }
        Err(_) => None,
    };

    let raw_matrix = font_dict
        .get(b"FontMatrix")
        .map_err(|_| Decline::UnsupportedFontMetrics)?;
    let matrix_items =
        resolve_array(document, raw_matrix).ok_or(Decline::UnsupportedFontMetrics)?;
    let font_matrix =
        Matrix2D::from_array(document, matrix_items).ok_or(Decline::UnsupportedFontMetrics)?;
    // Reject rotated, sheared, translated, singular, or inverted glyph spaces.
    if font_matrix.b != 0.0
        || font_matrix.c != 0.0
        || font_matrix.e != 0.0
        || font_matrix.f != 0.0
        || font_matrix.a <= 0.0
        || font_matrix.d <= 0.0
    {
        return Err(Decline::UnsupportedFontMetrics);
    }
    let is_standard_font_matrix =
        font_matrix.a == STANDARD_FONT_MATRIX_SCALE && font_matrix.d == STANDARD_FONT_MATRIX_SCALE;

    let dict_bbox = parse_rect_array(
        document,
        font_dict
            .get(b"FontBBox")
            .map_err(|_| Decline::UnsupportedFontMetrics)?,
    )?;
    let effective_bbox = match descriptor.and_then(|d| d.get(b"FontBBox").ok()) {
        Some(raw_desc_bbox) => {
            let (_, resolved) =
                resolve_object(document, raw_desc_bbox).ok_or(Decline::UnsupportedFontMetrics)?;
            if matches!(resolved, Object::Null) {
                dict_bbox
            } else {
                parse_rect_array(document, raw_desc_bbox)?
            }
        }
        None => dict_bbox,
    };
    let bbox_width = effective_bbox[2] - effective_bbox[0];
    let bbox_height = effective_bbox[3] - effective_bbox[1];
    if !bbox_width.is_finite() || !bbox_height.is_finite() {
        return Err(Decline::UnsupportedFontMetrics);
    }
    let non_standard_bbox_height = if is_standard_font_matrix {
        None
    } else {
        // With a non-standard `/FontMatrix`, an empty/zero `/FontBBox` forces
        // PDF.js to inspect `/CharProcs` for glyph bounds (`isCharBBox`).
        // Decline rather than executing `/CharProcs` or guessing bounds.
        if bbox_width <= 0.0 || bbox_height <= 0.0 {
            return Err(Decline::UnsupportedFontMetrics);
        }
        Some(bbox_height)
    };

    let first_char = resolve_byte_code(
        document,
        font_dict
            .get(b"FirstChar")
            .map_err(|_| Decline::UnsupportedFontMetrics)?,
    )?;
    let last_char = resolve_byte_code(
        document,
        font_dict
            .get(b"LastChar")
            .map_err(|_| Decline::UnsupportedFontMetrics)?,
    )?;
    if last_char < first_char {
        return Err(Decline::UnsupportedFontMetrics);
    }
    let expected_widths_len = usize::from(last_char - first_char) + 1;
    let raw_widths = font_dict
        .get(b"Widths")
        .map_err(|_| Decline::UnsupportedFontMetrics)?;
    let width_items = resolve_array(document, raw_widths).ok_or(Decline::UnsupportedFontMetrics)?;
    if width_items.is_empty() || width_items.len() > 256 || width_items.len() != expected_widths_len
    {
        return Err(Decline::UnsupportedFontMetrics);
    }
    let mut widths = Vec::with_capacity(width_items.len());
    for item in width_items {
        widths.push(resolve_number(document, item).ok_or(Decline::UnsupportedFontMetrics)?);
    }
    let missing_width = match descriptor.and_then(|d| d.get(b"MissingWidth").ok()) {
        Some(raw) => {
            let (_, resolved) =
                resolve_object(document, raw).ok_or(Decline::UnsupportedFontMetrics)?;
            if matches!(resolved, Object::Null) {
                0.0
            } else {
                resolve_number(document, raw).ok_or(Decline::UnsupportedFontMetrics)?
            }
        }
        None => 0.0,
    };

    let to_unicode =
        load_to_unicode(pdf, font_dict, 1, remaining_cmap_bytes)?.filter(|cmap| !cmap.is_empty());
    let encoding = parse_simple_encoding(
        document,
        font_dict,
        descriptor,
        b"",
        b"Type3",
        to_unicode.as_ref(),
    )?;
    let font_name = descriptor
        .and_then(|d| d.get(b"FontName").ok())
        .and_then(|v| resolve_name(document, v))
        .unwrap_or(b"");
    let style = infer_font_style(document, descriptor, font_name, false);
    let base_name = style_name.clone();
    Ok(Rc::new(ResolvedFont {
        style_name,
        base_name,
        style,
        metrics: ResolvedFontMetrics::Type3(Type3FontMetrics {
            first_char,
            widths,
            missing_width,
            font_matrix_x: font_matrix.a,
            font_matrix_y: font_matrix.d,
            non_standard_bbox_height,
        }),
        unicode: FontUnicode::Simple {
            encoding,
            to_unicode,
        },
    }))
}

fn parse_rect_array(document: &Document, object: &Object) -> Result<[f64; 4], Decline> {
    let items = resolve_array(document, object).ok_or(Decline::UnsupportedFontMetrics)?;
    if items.len() != 4 {
        return Err(Decline::UnsupportedFontMetrics);
    }
    let x0 = resolve_number(document, &items[0]).ok_or(Decline::UnsupportedFontMetrics)?;
    let y0 = resolve_number(document, &items[1]).ok_or(Decline::UnsupportedFontMetrics)?;
    let x1 = resolve_number(document, &items[2]).ok_or(Decline::UnsupportedFontMetrics)?;
    let y1 = resolve_number(document, &items[3]).ok_or(Decline::UnsupportedFontMetrics)?;
    Ok([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
}

fn resolve_byte_code(document: &Document, object: &Object) -> Result<u8, Decline> {
    let (_, resolved) = resolve_object(document, object).ok_or(Decline::UnsupportedFontMetrics)?;
    match *resolved {
        Object::Integer(n) => u8::try_from(n).map_err(|_| Decline::UnsupportedFontMetrics),
        _ => Err(Decline::UnsupportedFontMetrics),
    }
}

fn load_to_unicode<S: ByteSource>(
    pdf: &SourcePdf<S>,
    font_dict: &Dictionary,
    expected_code_len: u8,
    remaining_cmap_bytes: &mut usize,
) -> Result<Option<ToUnicodeCMap>, Decline> {
    let Ok(raw) = font_dict.get(b"ToUnicode") else {
        return Ok(None);
    };
    let (stream_id, resolved) =
        resolve_object(&pdf.document, raw).ok_or(Decline::MalformedToUnicodeCMap)?;
    match resolved {
        Object::Null => Ok(None),
        Object::Name(name) if matches!(name.as_slice(), b"Identity-H" | b"Identity-V") => {
            Ok(Some(ToUnicodeCMap::identity()))
        }
        Object::Stream(stream) => {
            let budget = MAX_CMAP_BYTES.min(*remaining_cmap_bytes);
            let bytes = read_and_decode_stream(pdf, stream_id, stream, MAX_CMAP_BYTES, budget)?;
            *remaining_cmap_bytes = remaining_cmap_bytes
                .checked_sub(bytes.len())
                .ok_or(Decline::BudgetExceeded)?;
            parse_to_unicode_cmap(&bytes, expected_code_len).map(Some)
        }
        _ => Err(Decline::MalformedToUnicodeCMap),
    }
}

fn unambiguous_default_encoding(
    subtype: &[u8],
    is_symbolic: bool,
    is_nonsymbolic: bool,
    is_symbol_font: bool,
) -> Option<BaseSimpleEncoding> {
    // Type 3 fonts define their own glyph set and have no implicit Latin encoding.
    if subtype == b"Type3" {
        return None;
    }
    if is_symbol_font {
        return Some(BaseSimpleEncoding::Symbol);
    }
    if is_symbolic {
        return None;
    }
    if subtype == b"TrueType" && !is_nonsymbolic {
        Some(BaseSimpleEncoding::WinAnsi)
    } else {
        Some(BaseSimpleEncoding::Standard)
    }
}

/// Returns `true` only when a partial `/ToUnicode` CMap is consistent with
/// ordinary printable ASCII (`0x20..=0x7E`), so unmapped ordinary ASCII codes
/// can match PDF.js's `hasEncoding == false` fallback without blind identity
/// guesses on remapped, subset-shifted, or symbolic fonts.
fn partial_to_unicode_allows_printable_ascii(cmap: &ToUnicodeCMap, is_embedded: bool) -> bool {
    let mut has_ascii_match = false;
    for code in 0u8..=0x7F {
        let Some(mapped) = cmap.lookup(u32::from(code)) else {
            continue;
        };
        if (0x20..=0x7E).contains(&code) {
            if mapped.len() == 1 && mapped.as_bytes()[0] == code {
                has_ascii_match = true;
            } else if !matches!(
                (code, mapped.as_ref()),
                (0x20, "\u{00A0}")
                    | (0x27, "\u{2019}")
                    | (0x60, "\u{2018}")
                    | (0x2D, "\u{2010}" | "\u{2212}")
            ) {
                return false;
            }
        } else if mapped.len() == 1 && (0x20..=0x7E).contains(&mapped.as_bytes()[0]) {
            // Single printable ASCII characters in control-code slots indicate
            // sequential GID subsetting rather than ASCII code layout.
            return false;
        }
    }
    !is_embedded || has_ascii_match
}

fn parse_simple_encoding(
    document: &Document,
    font_dict: &Dictionary,
    descriptor: Option<&Dictionary>,
    base_font: &[u8],
    subtype: &[u8],
    to_unicode: Option<&ToUnicodeCMap>,
) -> Result<SimpleCodeTable, Decline> {
    let has_to_unicode = to_unicode.is_some();
    let explicit_flags = descriptor
        .and_then(|d| d.get(b"Flags").ok())
        .and_then(|v| resolve_object(document, v))
        .and_then(|(_, o)| o.as_i64().ok());
    let has_font_file = |key: &[u8]| {
        descriptor.is_some_and(|d| {
            d.get(key)
                .ok()
                .is_some_and(|v| !matches!(resolve_object(document, v), Some((_, Object::Null))))
        })
    };
    let has_type1_program = has_font_file(b"FontFile") || has_font_file(b"FontFile3");
    let is_embedded = has_type1_program || has_font_file(b"FontFile2");
    let is_symbol_name = is_symbol_font_name(base_font);
    let is_symbol_font = !is_embedded && is_symbol_name;
    let other_symbol = is_other_symbolic_font_name(base_font);
    let is_symbolic = explicit_flags.is_some_and(|f| (f & 4) != 0)
        || other_symbol
        || (is_embedded && is_symbol_name);
    // Match PDF.js `translateFont`: absent `/FontDescriptor` synthesizes
    // Nonsymbolic (bit 6) for non-symbolic names, while a present descriptor
    // without integer `/Flags` defaults `flags = 0` (`is_nonsymbolic = false`).
    let is_nonsymbolic = match descriptor {
        None => !is_symbol_name && !other_symbol,
        Some(_) => explicit_flags.is_some_and(|f| (f & 32) != 0),
    };

    let raw_enc = match font_dict.get(b"Encoding") {
        Ok(obj) => {
            let (_, resolved) =
                resolve_object(document, obj).ok_or(Decline::UnsupportedEncoding)?;
            if matches!(resolved, Object::Null) {
                None
            } else {
                Some(resolved)
            }
        }
        Err(_) => None,
    };

    let absent_encoding_fallback = || -> Result<SimpleCodeTable, Decline> {
        if let Some(cmap) = to_unicode {
            if !is_symbolic
                && !is_symbol_font
                && partial_to_unicode_allows_printable_ascii(cmap, is_embedded)
            {
                Ok(SimpleCodeTable::PrintableAscii)
            } else {
                Ok(SimpleCodeTable::None)
            }
        } else if is_embedded {
            Err(Decline::UnsupportedEncoding)
        } else if let Some(base) =
            unambiguous_default_encoding(subtype, is_symbolic, is_nonsymbolic, is_symbol_font)
        {
            Ok(SimpleCodeTable::Base(base))
        } else {
            Err(Decline::UnsupportedEncoding)
        }
    };

    let type3 = subtype == b"Type3";
    match raw_enc {
        None if type3 => Err(Decline::UnsupportedEncoding),
        None => absent_encoding_fallback(),
        // Type 3 has no fallback mapping for codes missing from a supplied ToUnicode.
        Some(Object::Name(_)) if type3 && has_to_unicode => Ok(SimpleCodeTable::None),
        Some(Object::Name(name)) => {
            if is_symbol_font {
                // ISO 32000-1 §9.6.6 + PDF.js: unembedded Symbol ignores named base encoding
                // (so `hasEncoding` is false when a `/ToUnicode` map is present).
                if has_to_unicode {
                    Ok(SimpleCodeTable::None)
                } else {
                    Ok(SimpleCodeTable::Base(BaseSimpleEncoding::Symbol))
                }
            } else if let Some(base) = BaseSimpleEncoding::from_name(name) {
                Ok(SimpleCodeTable::Base(base))
            } else if has_to_unicode {
                Ok(SimpleCodeTable::None)
            } else {
                Err(Decline::UnsupportedEncoding)
            }
        }
        Some(Object::Dictionary(enc_dict)) => {
            let diff_items = match enc_dict.get(b"Differences") {
                Ok(raw_diff) => {
                    let (_, resolved_diff) =
                        resolve_object(document, raw_diff).ok_or(Decline::UnsupportedEncoding)?;
                    match resolved_diff {
                        Object::Null => None,
                        Object::Array(items) => {
                            if items.len() > MAX_DIFFERENCES_LEN {
                                return Err(Decline::BudgetExceeded);
                            }
                            Some(items.as_slice())
                        }
                        _ => return Err(Decline::UnsupportedEncoding),
                    }
                }
                Err(_) => None,
            };
            let has_differences = diff_items.is_some_and(|items| !items.is_empty());
            let effective_symbolic =
                is_symbolic && !(subtype == b"TrueType" && is_nonsymbolic && has_differences);

            enum ExplicitBase {
                Absent,
                Known(BaseSimpleEncoding),
                Unknown,
            }

            let explicit_base = match enc_dict.get(b"BaseEncoding") {
                Ok(v) => {
                    let (_, resolved) =
                        resolve_object(document, v).ok_or(Decline::UnsupportedEncoding)?;
                    match resolved {
                        Object::Null => ExplicitBase::Absent,
                        Object::Name(_) if is_symbol_font => ExplicitBase::Absent,
                        Object::Name(name) => match BaseSimpleEncoding::from_name(name) {
                            Some(b) => ExplicitBase::Known(b),
                            None if has_to_unicode => ExplicitBase::Unknown,
                            None => return Err(Decline::UnsupportedEncoding),
                        },
                        _ => return Err(Decline::UnsupportedEncoding),
                    }
                }
                Err(_) => ExplicitBase::Absent,
            };

            // An encoding dict with neither /BaseEncoding nor /Differences has
            // `hasEncoding == false` in PDF.js and behaves like an absent /Encoding.
            if !type3 && matches!(explicit_base, ExplicitBase::Absent) && !has_differences {
                return absent_encoding_fallback();
            }

            let (base, explicit_base_for_identity) = match explicit_base {
                ExplicitBase::Known(b) => (Some(b), Some(b)),
                ExplicitBase::Unknown => (None, None),
                ExplicitBase::Absent => {
                    // With non-empty /Differences (PDF.js `hasEncoding == true`):
                    // - unembedded fonts have no built-in program encoding;
                    // - with partial /ToUnicode, PDF.js skips `adjustType1ToUnicode`
                    //   and `adjustTrueTypeToUnicode` and amends from defaultEncoding;
                    // - embedded TrueType (`/FontFile2`) has no Type1 builtInEncoding
                    //   and PDF.js skips `adjustTrueTypeToUnicode` when `hasEncoding`.
                    // Embedded Type1/CFF without /ToUnicode stays `None` because
                    // `adjustType1ToUnicode` applies the program's builtInEncoding.
                    let allow_implicit_base = !is_embedded
                        || has_to_unicode
                        || (subtype == b"TrueType" && !has_type1_program);
                    let implicit = allow_implicit_base
                        .then(|| {
                            unambiguous_default_encoding(
                                subtype,
                                effective_symbolic,
                                is_nonsymbolic,
                                is_symbol_font,
                            )
                        })
                        .flatten();
                    (implicit, None)
                }
            };

            let mut differences = HashMap::new();
            if let Some(items) = diff_items {
                let mut current_code: Option<u16> = None;
                for item in items {
                    let (_, entry) =
                        resolve_object(document, item).ok_or(Decline::UnsupportedEncoding)?;
                    match entry {
                        Object::Integer(n) => {
                            let code = u16::try_from(*n)
                                .ok()
                                .filter(|&c| c <= 255)
                                .ok_or(Decline::UnsupportedEncoding)?;
                            current_code = Some(code);
                        }
                        Object::Name(glyph_name) => {
                            let code = current_code.ok_or(Decline::UnsupportedEncoding)?;
                            current_code = Some(code.saturating_add(1));
                            if code <= 255 && type3 {
                                // Type 3 glyphs are arbitrary programs. Only explicit glyph
                                // names can identify text, and .notdef masks the base glyph.
                                if !has_to_unicode {
                                    let mapped = if glyph_name == b".notdef" {
                                        None
                                    } else {
                                        resolve_glyph_name(glyph_name)
                                    };
                                    differences.insert(code as u8, mapped);
                                }
                            } else if code <= 255 {
                                // Match PDF.js `_simpleFontToUnicode`: `.notdef` in /Differences
                                // leaves BaseEncoding intact rather than masking it.
                                if glyph_name == b".notdef" {
                                    continue;
                                }
                                differences.insert(
                                    code as u8,
                                    resolve_glyph_name_for_code(
                                        glyph_name,
                                        code as u8,
                                        explicit_base_for_identity,
                                    ),
                                );
                            }
                        }
                        _ => return Err(Decline::UnsupportedEncoding),
                    }
                }
            }
            if type3 && has_to_unicode {
                return Ok(SimpleCodeTable::None);
            }
            if type3 && base.is_none() && diff_items.is_none() {
                return Err(Decline::UnsupportedEncoding);
            }
            Ok(SimpleCodeTable::Custom { base, differences })
        }
        Some(_) => Err(Decline::UnsupportedEncoding),
    }
}

fn infer_font_style(
    document: &Document,
    descriptor: Option<&Dictionary>,
    base_font: &[u8],
    vertical: bool,
) -> PdfTextStyle {
    let flags = descriptor
        .and_then(|d| d.get(b"Flags").ok())
        .and_then(|v| resolve_object(document, v))
        .and_then(|(_, o)| o.as_i64().ok())
        .unwrap_or(0);
    let base_lower = String::from_utf8_lossy(base_font).to_ascii_lowercase();
    let font_family =
        if (flags & 1) != 0 || base_lower.contains("courier") || base_lower.contains("mono") {
            "monospace"
        } else if (flags & 2) != 0
            || base_lower.contains("times")
            || base_lower.contains("serif")
            || base_lower.contains("georgia")
            || base_lower.contains("garamond")
        {
            "serif"
        } else {
            "sans-serif"
        }
        .to_string();

    let mut ascent = descriptor
        .and_then(|d| d.get(b"Ascent").ok())
        .and_then(|v| resolve_number(document, v))
        .filter(|&v| v != 0.0)
        .map(|v| v / 1000.0);
    let mut descent = descriptor
        .and_then(|d| d.get(b"Descent").ok())
        .and_then(|v| resolve_number(document, v))
        .filter(|&v| v != 0.0)
        .map(|v| v / 1000.0);

    if ascent.is_none() || descent.is_none() {
        if let Some(bbox) = descriptor
            .and_then(|d| d.get(b"FontBBox").ok())
            .and_then(|v| resolve_array(document, v))
            .filter(|a| a.len() == 4)
        {
            if descent.is_none() {
                descent = resolve_number(document, &bbox[1])
                    .filter(|&v| v != 0.0)
                    .map(|v| v / 1000.0);
            }
            if ascent.is_none() {
                ascent = resolve_number(document, &bbox[3])
                    .filter(|&v| v != 0.0)
                    .map(|v| v / 1000.0);
            }
        }
    }

    if let Some(d) = descent {
        if d > 0.0 {
            descent = Some(-d);
        }
    }

    let (default_ascent, default_descent) = match base_font {
        b"Helvetica" | b"Helvetica-Bold" | b"Helvetica-Oblique" | b"Helvetica-BoldOblique" => {
            (0.718, -0.207)
        }
        b"Times-Roman" | b"Times-Bold" | b"Times-Italic" | b"Times-BoldItalic" => (0.683, -0.217),
        b"Courier" | b"Courier-Bold" | b"Courier-Oblique" | b"Courier-BoldOblique" => {
            (0.629, -0.157)
        }
        _ => (0.8, -0.2),
    };

    PdfTextStyle {
        font_family,
        ascent: Some(ascent.unwrap_or(default_ascent)),
        descent: Some(descent.unwrap_or(default_descent)),
        vertical,
    }
}
