//! Font metrics, simple encodings (via `lopdf` built-in tables + AGL),
//! `/ToUnicode` CMap loading, and style inference for `viewer_text`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

use lopdf::{dictionary, Dictionary, Document, Encoding, Object, ObjectId};

use super::cmap::{parse_to_unicode_cmap, ToUnicodeCMap};
use super::pdf_helpers::{
    read_and_decode_stream, resolve_array, resolve_dict, resolve_name, resolve_number,
    resolve_object,
};
use super::{Decline, PdfTextStyle, MAX_CMAP_BYTES, MAX_DIFFERENCES_LEN, MAX_FONTS};
use crate::{ByteSource, FontMetrics, SourcePdf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseSimpleEncoding {
    WinAnsi,
    MacRoman,
    Standard,
}

impl BaseSimpleEncoding {
    fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"WinAnsiEncoding" => Some(Self::WinAnsi),
            b"MacRomanEncoding" => Some(Self::MacRoman),
            b"StandardEncoding" => Some(Self::Standard),
            _ => None,
        }
    }

    fn pdf_name(self) -> &'static [u8] {
        match self {
            Self::WinAnsi => b"WinAnsiEncoding",
            Self::MacRoman => b"MacRomanEncoding",
            Self::Standard => b"StandardEncoding",
        }
    }

    /// Decodes a single byte using `lopdf`'s built-in encoding tables (cached
    /// once per process to avoid copying 256-entry tables).
    fn decode_byte(self, code: u8) -> Option<char> {
        static WIN_ANSI: OnceLock<[Option<char>; 256]> = OnceLock::new();
        static MAC_ROMAN: OnceLock<[Option<char>; 256]> = OnceLock::new();
        static STANDARD: OnceLock<[Option<char>; 256]> = OnceLock::new();

        let table = match self {
            Self::WinAnsi => WIN_ANSI.get_or_init(|| build_base_table(self.pdf_name())),
            Self::MacRoman => MAC_ROMAN.get_or_init(|| build_base_table(self.pdf_name())),
            Self::Standard => STANDARD.get_or_init(|| build_base_table(self.pdf_name())),
        };
        table[usize::from(code)]
    }
}

fn build_base_table(encoding_name: &[u8]) -> [Option<char>; 256] {
    let empty_doc = Document::new();
    let font_dict = dictionary! {
        "Type" => "Font",
        "Encoding" => Object::Name(encoding_name.to_vec()),
    };
    let mut table = [None; 256];
    let Ok(encoding) = font_dict.get_font_encoding_with_limit(&empty_doc, 0) else {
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
/// delegating single-component lookup to `lopdf`'s built-in 3,800-entry AGL table.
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

fn resolve_single_glyph_component(name: &str) -> Option<String> {
    // Match PDF.js `GlyphsUnicode` for nbspace and soft hyphen in /Differences.
    match name {
        "nbspace" | "nonbreakingspace" => return Some(" ".to_string()),
        "sfthyphen" | "softhyphen" => return Some("-".to_string()),
        _ => {}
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
    let empty_doc = Document::new();
    let font_dict = dictionary! {
        "Type" => "Font",
        "Encoding" => dictionary! {
            "BaseEncoding" => "StandardEncoding",
            "Differences" => vec![Object::Integer(0), Object::Name(name.as_bytes().to_vec())],
        },
    };
    let encoding = font_dict.get_font_encoding_with_limit(&empty_doc, 0).ok()?;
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
    Type0 {
        to_unicode: ToUnicodeCMap,
    },
}

pub(super) struct ResolvedFont {
    pub(super) style_name: String,
    pub(super) base_name: String,
    pub(super) style: PdfTextStyle,
    metrics: FontMetrics,
    unicode: FontUnicode,
}

impl ResolvedFont {
    pub(super) fn word_spacing_applies(&self, code: u16) -> bool {
        self.metrics.word_spacing_applies(code)
    }

    /// Decodes a raw PDF show-string into `(char_code, width, unicode_text)`,
    /// reusing `FontMetrics::{glyphs, width}` and enforcing the page glyph budget.
    pub(super) fn decode_codes(
        &self,
        bytes: &[u8],
        glyphs_left: &mut usize,
    ) -> Result<Vec<(u16, f64, String)>, Decline> {
        let glyphs = self
            .metrics
            .glyphs(bytes)
            .map_err(|_| Decline::MalformedOperator)?;
        *glyphs_left = glyphs_left
            .checked_sub(glyphs.len())
            .ok_or(Decline::BudgetExceeded)?;
        let mut out = Vec::with_capacity(glyphs.len());
        for (code, _) in glyphs {
            let width = self
                .metrics
                .width(code)
                .map_err(|_| Decline::UnsupportedFontMetrics)?;
            let text = match &self.unicode {
                FontUnicode::Simple {
                    encoding,
                    to_unicode,
                } => to_unicode
                    .as_ref()
                    .and_then(|cmap| cmap.lookup(code))
                    .or_else(|| u8::try_from(code).ok().and_then(|b| encoding.decode(b)))
                    .ok_or(Decline::UnmappedCharacterCode)?,
                FontUnicode::Type0 { to_unicode } => to_unicode
                    .lookup(code)
                    .ok_or(Decline::UnmappedCharacterCode)?,
            };
            out.push((code, width, text.into_owned()));
        }
        Ok(out)
    }

    /// Measures glyph widths only (used inside `/ActualText` where Unicode comes
    /// from the replacement string, while still validating code boundaries and widths).
    pub(super) fn measure_codes_for_actual_text(
        &self,
        bytes: &[u8],
        glyphs_left: &mut usize,
    ) -> Result<Vec<(u16, f64)>, Decline> {
        let glyphs = self
            .metrics
            .glyphs(bytes)
            .map_err(|_| Decline::MalformedOperator)?;
        *glyphs_left = glyphs_left
            .checked_sub(glyphs.len())
            .ok_or(Decline::BudgetExceeded)?;
        let mut out = Vec::with_capacity(glyphs.len());
        for (code, _) in glyphs {
            let width = self
                .metrics
                .width(code)
                .map_err(|_| Decline::UnsupportedFontMetrics)?;
            out.push((code, width));
        }
        Ok(out)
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

fn is_standard_latin_14(base_font: &[u8]) -> bool {
    matches!(
        base_font,
        b"Helvetica"
            | b"Helvetica-Bold"
            | b"Helvetica-Oblique"
            | b"Helvetica-BoldOblique"
            | b"Times-Roman"
            | b"Times-Bold"
            | b"Times-Italic"
            | b"Times-BoldItalic"
            | b"Courier"
            | b"Courier-Bold"
            | b"Courier-Oblique"
            | b"Courier-BoldOblique"
    )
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
            let encoding = font_dict
                .get(b"Encoding")
                .ok()
                .and_then(|v| resolve_name(document, v))
                .ok_or(Decline::UnsupportedEncoding)?;
            if encoding == b"Identity-V" {
                return Err(Decline::UnsupportedVerticalFont);
            }
            if encoding != b"Identity-H" {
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
            // Pre-validate /DW and /W types before calling `parse_font_metrics`
            // so malformed entries fail closed rather than falling back to defaults.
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
            let metrics = crate::parse_font_metrics(document, font_obj)
                .map_err(|_| Decline::UnsupportedFontMetrics)?;
            let to_unicode = load_to_unicode(pdf, font_dict, 2, remaining_cmap_bytes)?
                .ok_or(Decline::UnsupportedEncoding)?;
            let descriptor = descendant
                .get(b"FontDescriptor")
                .ok()
                .and_then(|v| resolve_dict(document, v))
                .map(|(_, d)| d);
            let style = infer_font_style(document, descriptor, base_font);
            Ok(Rc::new(ResolvedFont {
                style_name,
                base_name,
                style,
                metrics,
                unicode: FontUnicode::Type0 { to_unicode },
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
            let to_unicode = load_to_unicode(pdf, font_dict, 1, remaining_cmap_bytes)?;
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
                to_unicode.is_some(),
            )?;
            let style = infer_font_style(document, descriptor, base_font);
            Ok(Rc::new(ResolvedFont {
                style_name,
                base_name,
                style,
                metrics,
                unicode: FontUnicode::Simple {
                    encoding,
                    to_unicode,
                },
            }))
        }
        _ => Err(Decline::UnsupportedFont),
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
    if matches!(resolved, Object::Null) {
        return Ok(None);
    }
    let stream = resolved
        .as_stream()
        .map_err(|_| Decline::MalformedToUnicodeCMap)?;
    let budget = MAX_CMAP_BYTES.min(*remaining_cmap_bytes);
    let bytes = read_and_decode_stream(pdf, stream_id, stream, MAX_CMAP_BYTES, budget)?;
    *remaining_cmap_bytes = remaining_cmap_bytes
        .checked_sub(bytes.len())
        .ok_or(Decline::BudgetExceeded)?;
    parse_to_unicode_cmap(&bytes, expected_code_len).map(Some)
}

fn parse_simple_encoding(
    document: &Document,
    font_dict: &Dictionary,
    descriptor: Option<&Dictionary>,
    base_font: &[u8],
    subtype: &[u8],
    has_to_unicode: bool,
) -> Result<SimpleCodeTable, Decline> {
    let flags = descriptor
        .and_then(|d| d.get(b"Flags").ok())
        .and_then(|v| resolve_object(document, v))
        .and_then(|(_, o)| o.as_i64().ok())
        .unwrap_or(0);
    let is_symbolic = (flags & 4) != 0;
    let is_embedded = descriptor.is_some_and(|d| {
        [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"]
            .iter()
            .any(|k| d.has(k))
    });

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

    match raw_enc {
        None => {
            if !is_symbolic
                && !is_embedded
                && subtype == b"Type1"
                && is_standard_latin_14(base_font)
            {
                Ok(SimpleCodeTable::Base(BaseSimpleEncoding::Standard))
            } else if has_to_unicode {
                Ok(SimpleCodeTable::None)
            } else {
                Err(Decline::UnsupportedEncoding)
            }
        }
        Some(Object::Name(name)) => {
            if let Some(base) = BaseSimpleEncoding::from_name(name) {
                Ok(SimpleCodeTable::Base(base))
            } else if has_to_unicode {
                Ok(SimpleCodeTable::None)
            } else {
                Err(Decline::UnsupportedEncoding)
            }
        }
        Some(Object::Dictionary(enc_dict)) => {
            let base = match enc_dict.get(b"BaseEncoding") {
                Ok(v) => {
                    let (_, resolved) =
                        resolve_object(document, v).ok_or(Decline::UnsupportedEncoding)?;
                    match resolved {
                        Object::Null => None,
                        Object::Name(name) => match BaseSimpleEncoding::from_name(name) {
                            Some(b) => Some(b),
                            None if has_to_unicode => None,
                            None => return Err(Decline::UnsupportedEncoding),
                        },
                        _ => return Err(Decline::UnsupportedEncoding),
                    }
                }
                Err(_) => {
                    if !is_symbolic
                        && !is_embedded
                        && subtype == b"Type1"
                        && is_standard_latin_14(base_font)
                    {
                        Some(BaseSimpleEncoding::Standard)
                    } else {
                        None
                    }
                }
            };
            let mut differences = HashMap::new();
            if let Ok(raw_diff) = enc_dict.get(b"Differences") {
                let (_, resolved_diff) =
                    resolve_object(document, raw_diff).ok_or(Decline::UnsupportedEncoding)?;
                if !matches!(resolved_diff, Object::Null) {
                    let items = resolved_diff
                        .as_array()
                        .map_err(|_| Decline::UnsupportedEncoding)?;
                    if items.len() > MAX_DIFFERENCES_LEN {
                        return Err(Decline::BudgetExceeded);
                    }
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
                                if code > 255 {
                                    return Err(Decline::UnsupportedEncoding);
                                }
                                differences.insert(code as u8, resolve_glyph_name(glyph_name));
                                current_code = Some(code + 1);
                            }
                            _ => return Err(Decline::UnsupportedEncoding),
                        }
                    }
                }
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
        vertical: false,
    }
}
