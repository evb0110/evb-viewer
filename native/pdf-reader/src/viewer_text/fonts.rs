//! Font metrics, simple encodings (via `lopdf` built-in tables + AGL + Symbol),
//! `/ToUnicode` CMap loading, and style inference for `viewer_text`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

use lopdf::{dictionary, Dictionary, Document, Encoding, Object, ObjectId};

use super::builtin_encoding::{
    load_embedded_ps_builtin_encoding, resolve_builtin_to_base_or_map, MAX_TOTAL_FONT_PROGRAM_BYTES,
};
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
use crate::font_metrics::{parse_font_metrics, FontMetrics};
use crate::pdf_source::{ByteSource, SourcePdf};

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
pub(super) enum BaseSimpleEncoding {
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
    if name.is_empty() || name.starts_with('.') {
        return None;
    }
    // Strip variant suffix after the first '.' per AGLFN specification.
    let base = name.split('.').next().unwrap_or(name);
    if base.contains('_') {
        // Exact ligature names take precedence over AGL concatenation.
        if let Some(ch) = lookup_pdfjs_glyph_override(base) {
            return Some(ch.to_string());
        }
        let mut combined = String::new();
        for part in base.split('_') {
            combined.push_str(&resolve_single_glyph_component(part)?);
        }
        return (!combined.is_empty()).then_some(combined);
    }
    resolve_single_glyph_component(base)
}

/// Compact Unicode names matching the byte code refer to the explicit
/// base encoding in PDF.js. Numeric glyph ids alone never prove Unicode.
fn resolve_glyph_name_for_code(
    name: &[u8],
    code: u8,
    base: Option<BaseSimpleEncoding>,
    type3: bool,
    hex_c: bool,
    is_symbol_name: bool,
) -> Option<String> {
    let explicit = base.filter(|b| {
        matches!(
            b,
            BaseSimpleEncoding::WinAnsi
                | BaseSimpleEncoding::MacRoman
                | BaseSimpleEncoding::MacExpert
        )
    });
    if let Some(text) = resolve_glyph_name(name) {
        let hex = name
            .strip_prefix(b"uni")
            .or_else(|| name.strip_prefix(b"u"));
        if code != 0
            && hex
                .is_some_and(|h| (4..=6).contains(&h.len()) && h.iter().all(u8::is_ascii_hexdigit))
            && text.chars().eq([char::from(code)])
        {
            if let Some(ch) = explicit.and_then(|b| b.decode_byte(code)) {
                return Some(ch.to_string());
            }
        }
        return Some(text);
    }
    if is_symbol_name {
        if let Some((b'c' | b'C', digits)) = name.split_first() {
            if (1..=3).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit) {
                if let Some(sym_code) = std::str::from_utf8(digits)
                    .ok()
                    .and_then(|s| s.parse::<u16>().ok())
                    .and_then(|n| u8::try_from(n).ok())
                {
                    if let Some(ch) = BaseSimpleEncoding::Symbol.decode_byte(sym_code) {
                        return Some(ch.to_string());
                    }
                }
            }
        }
    }
    if type3 || code == 0 {
        return None;
    }
    let (prefix, digits) = name.split_first()?;
    let radix = match prefix {
        b'G' if digits.len() == 2 => 16,
        b'g' if digits.len() == 4 => 16,
        b'C' | b'c' if (2..=3).contains(&digits.len()) => {
            if hex_c {
                16
            } else {
                10
            }
        }
        _ => return None,
    };
    if !digits.iter().all(u8::is_ascii_hexdigit)
        || u8::from_str_radix(std::str::from_utf8(digits).ok()?, radix).ok()? != code
    {
        return None;
    }
    explicit?.decode_byte(code).map(|ch| ch.to_string())
}

/// Exact PDF.js `GlyphsUnicode` entries missing from or differing in `lopdf`'s AGL table.
fn lookup_pdfjs_glyph_override(name: &str) -> Option<char> {
    Some(match name {
        "controlNULL" => '\0',
        "f_f" => '\u{FB00}',
        "f_i" => '\u{FB01}',
        "f_l" => '\u{FB02}',
        "f_f_i" => '\u{FB03}',
        "f_f_l" => '\u{FB04}',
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
        "arrowvertex" => '\u{F8E6}',
        "braceex" => '\u{F8F4}',
        "braceleftmid" => '\u{F8F2}',
        "bracerightmid" => '\u{F8FD}',
        "dotlessj" => '\u{F6BE}',
        "parenleftex" => '\u{F8EC}',
        "parenrightex" => '\u{F8F7}',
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
        // TeX / Computer Modern / AMS / Euler math glyph names (CMMI, CMSY, CMEX, MSAM, MSBM, EUEX)
        "parenleftbig" | "parenleftBig" | "parenleftbigg" | "parenleftBigg" | "parenlefttp"
        | "parenleftbt" => '(',
        "parenrightbig" | "parenrightBig" | "parenrightbigg" | "parenrightBigg"
        | "parenrighttp" | "parenrightbt" => ')',
        "bracketleftbig" | "bracketleftBig" | "bracketleftbigg" | "bracketleftBigg"
        | "bracketlefttp" | "bracketleftbt" | "bracketleftex" => '[',
        "bracketrightbig" | "bracketrightBig" | "bracketrightbigg" | "bracketrightBigg"
        | "bracketrighttp" | "bracketrightbt" | "bracketrightex" => ']',
        "braceleftbig" | "braceleftBig" | "braceleftbigg" | "braceleftBigg" | "bracelefttp"
        | "braceleftbt" => '{',
        "bracerightbig" | "bracerightBig" | "bracerightbigg" | "bracerightBigg"
        | "bracerighttp" | "bracerightbt" => '}',
        "floorleftbig" | "floorleftBig" | "floorleftbigg" | "floorleftBigg" => '\u{230A}',
        "floorrightbig" | "floorrightBig" | "floorrightbigg" | "floorrightBigg" => '\u{230B}',
        "ceilingleftbig" | "ceilingleftBig" | "ceilingleftbigg" | "ceilingleftBigg" => '\u{2308}',
        "ceilingrightbig" | "ceilingrightBig" | "ceilingrightbigg" | "ceilingrightBigg" => {
            '\u{2309}'
        }
        "radicalbig" | "radicalBig" | "radicalbigg" | "radicalBigg" | "radicalbt" => '\u{221A}',
        "summationdisplay" | "summationtext" => '\u{2211}',
        "productdisplay" | "producttext" => '\u{220F}',
        "coproductdisplay" | "coproducttext" => '\u{2210}',
        "integraldisplay" | "integraltext" => '\u{222B}',
        "contintegraldisplay" | "contintegraltext" => '\u{222E}',
        "uniondisplay" | "uniontext" => '\u{22C3}',
        "intersectiondisplay" | "intersectiontext" => '\u{22C2}',
        "unionmultidisplay" | "unionmultitext" => '\u{2A04}',
        "unionsqdisplay" | "unionsqtext" => '\u{2A06}',
        "circledotdisplay" | "circledottext" => '\u{2299}',
        "circleplusdisplay" | "circleplustext" => '\u{2295}',
        "circlemultiplydisplay" | "circlemultiplytext" => '\u{2297}',
        "lessorequalslant" => '\u{2A7D}',
        "greaterorequalslant" => '\u{2A7E}',
        "lessmuch" => '\u{226A}',
        "greatermuch" => '\u{226B}',
        "propersubset" => '\u{2282}',
        "propersuperset" => '\u{2283}',
        "reflexsubset" => '\u{2286}',
        "reflexsuperset" => '\u{2287}',
        "owner" => '\u{220B}',
        "negationslash" => '\u{0338}',
        "vector" => '\u{20D7}',
        "precedes" => '\u{227A}',
        "follows" => '\u{227B}',
        "precedesequal" => '\u{227C}',
        "followsequal" => '\u{227D}',
        "similarequal" => '\u{2243}',
        "turnstileleft" => '\u{22A2}',
        "turnstileright" => '\u{22A3}',
        "latticetop" => '\u{22A4}',
        "circledot" => '\u{2299}',
        "circleminus" => '\u{2296}',
        "circledivide" => '\u{2298}',
        "diamondmath" => '\u{22C4}',
        "hatwide" | "hatwider" => '\u{0302}',
        "wreathproduct" => '\u{2240}',
        "star" => '\u{22C6}',
        "unionmulti" => '\u{228E}',
        "unionsq" => '\u{2294}',
        "intersectionsq" => '\u{2293}',
        "openbullet" => '\u{25E6}',
        "mapsto" => '\u{21A6}',
        "arrownortheast" => '\u{2197}',
        "arrowsoutheast" => '\u{2198}',
        "arrownorthwest" => '\u{2196}',
        "arrowsouthwest" => '\u{2199}',
        "harpoonleftup" => '\u{21BC}',
        "harpoonleftdown" => '\u{21BD}',
        "harpoonrightup" => '\u{21C0}',
        "harpoonrightdown" => '\u{21C1}',
        "epsilon1" => '\u{03F5}',
        "rho1" => '\u{03F1}',
        "kappa1" => '\u{03F0}',
        "lessorequal" => '\u{2264}',
        "greaterorequal" => '\u{2265}',
        "notless" => '\u{226E}',
        "notgreater" => '\u{226F}',
        "notlessorequal" => '\u{2270}',
        "notgreaterorequal" => '\u{2271}',
        "notelement" => '\u{2209}',
        "notpropersubset" => '\u{2284}',
        "notpropersuperset" => '\u{2285}',
        "notreflexsubset" => '\u{2288}',
        "notreflexsuperset" => '\u{2289}',
        "because" => '\u{2235}',
        "measuredangle" => '\u{2221}',
        "sphericalangle" => '\u{2222}',
        "checkmark" => '\u{2713}',
        "square" => '\u{25A1}',
        "blacksquare" => '\u{25A0}',
        "dotplus" => '\u{2214}',
        "ltimes" => '\u{22C9}',
        "rtimes" => '\u{22CA}',
        "setminus" => '\u{2216}',
        _ => return None,
    })
}

/// Adobe Glyph List 2.0 entries with multiple Unicode scalars. The
/// single-character lookup below would silently discard all but the first.
/// Copyright 2002-2019 Adobe, BSD-3-Clause. See Adobe-Glyph-List.txt.
fn glyph_sequence(name: &str) -> Option<&'static str> {
    Some(match name {
        "dalethatafpatah" | "dalethatafpatahhebrew" => "\u{05D3}\u{05B2}",
        "dalethatafsegol" | "dalethatafsegolhebrew" => "\u{05D3}\u{05B1}",
        "dalethiriq" | "dalethiriqhebrew" => "\u{05D3}\u{05B4}",
        "daletholam" | "daletholamhebrew" => "\u{05D3}\u{05B9}",
        "daletpatah" | "daletpatahhebrew" => "\u{05D3}\u{05B7}",
        "daletqamats" | "daletqamatshebrew" => "\u{05D3}\u{05B8}",
        "daletqubuts" | "daletqubutshebrew" => "\u{05D3}\u{05BB}",
        "daletsegol" | "daletsegolhebrew" => "\u{05D3}\u{05B6}",
        "daletsheva" | "daletshevahebrew" => "\u{05D3}\u{05B0}",
        "dalettsere" | "dalettserehebrew" => "\u{05D3}\u{05B5}",
        "finalkafqamats" | "finalkafqamatshebrew" => "\u{05DA}\u{05B8}",
        "finalkafsheva" | "finalkafshevahebrew" => "\u{05DA}\u{05B0}",
        "hamzadammaarabic" => "\u{0621}\u{064F}",
        "hamzadammatanarabic" => "\u{0621}\u{064C}",
        "hamzafathaarabic" => "\u{0621}\u{064E}",
        "hamzafathatanarabic" => "\u{0621}\u{064B}",
        "hamzalowkasraarabic" => "\u{0621}\u{0650}",
        "hamzalowkasratanarabic" => "\u{0621}\u{064D}",
        "hamzasukunarabic" => "\u{0621}\u{0652}",
        "lamedholam" | "lamedholamhebrew" => "\u{05DC}\u{05B9}",
        "lamedholamdagesh" | "lamedholamdageshhebrew" => "\u{05DC}\u{05B9}\u{05BC}",
        "lammeemjeeminitialarabic" => "\u{FEDF}\u{FEE4}\u{FEA0}",
        "lammeemkhahinitialarabic" => "\u{FEDF}\u{FEE4}\u{FEA8}",
        "noonhehinitialarabic" => "\u{FEE7}\u{FEEC}",
        "qofhatafpatah" | "qofhatafpatahhebrew" => "\u{05E7}\u{05B2}",
        "qofhatafsegol" | "qofhatafsegolhebrew" => "\u{05E7}\u{05B1}",
        "qofhiriq" | "qofhiriqhebrew" => "\u{05E7}\u{05B4}",
        "qofholam" | "qofholamhebrew" => "\u{05E7}\u{05B9}",
        "qofpatah" | "qofpatahhebrew" => "\u{05E7}\u{05B7}",
        "qofqamats" | "qofqamatshebrew" => "\u{05E7}\u{05B8}",
        "qofqubuts" | "qofqubutshebrew" => "\u{05E7}\u{05BB}",
        "qofsegol" | "qofsegolhebrew" => "\u{05E7}\u{05B6}",
        "qofsheva" | "qofshevahebrew" => "\u{05E7}\u{05B0}",
        "qoftsere" | "qoftserehebrew" => "\u{05E7}\u{05B5}",
        "rehyehaleflamarabic" => "\u{0631}\u{FEF3}\u{FE8E}\u{0644}",
        "reshhatafpatah" | "reshhatafpatahhebrew" => "\u{05E8}\u{05B2}",
        "reshhatafsegol" | "reshhatafsegolhebrew" => "\u{05E8}\u{05B1}",
        "reshhiriq" | "reshhiriqhebrew" => "\u{05E8}\u{05B4}",
        "reshholam" | "reshholamhebrew" => "\u{05E8}\u{05B9}",
        "reshpatah" | "reshpatahhebrew" => "\u{05E8}\u{05B7}",
        "reshqamats" | "reshqamatshebrew" => "\u{05E8}\u{05B8}",
        "reshqubuts" | "reshqubutshebrew" => "\u{05E8}\u{05BB}",
        "reshsegol" | "reshsegolhebrew" => "\u{05E8}\u{05B6}",
        "reshsheva" | "reshshevahebrew" => "\u{05E8}\u{05B0}",
        "reshtsere" | "reshtserehebrew" => "\u{05E8}\u{05B5}",
        "shaddafathatanarabic" => "\u{0651}\u{064B}",
        "tchehmeeminitialarabic" => "\u{FB7C}\u{FEE4}",
        _ => return None,
    })
}

fn resolve_single_glyph_component(name: &str) -> Option<String> {
    if let Some(sequence) = glyph_sequence(name) {
        return Some(sequence.to_string());
    }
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

/// Glyph names the memo below keeps: the Adobe Glyph List has about 4,500,
/// and retained names use at most 512 KiB of string storage.
const AGL_MEMO_MAX_NAMES: usize = 8_192;
const AGL_MEMO_MAX_NAME_BYTES: usize = 64;

/// Looks a glyph name up in `lopdf`'s Adobe Glyph List table. Each lookup
/// builds an encoding, so each name's answer is kept for the thread's life:
/// the table is static, so an answer never goes stale.
fn lookup_lopdf_agl_glyph(name: &str) -> Option<char> {
    thread_local! {
        static MEMO: std::cell::RefCell<HashMap<Box<str>, Option<char>>> =
            std::cell::RefCell::new(HashMap::new());
    }
    if let Some(known) = MEMO.with(|memo| memo.borrow().get(name).copied()) {
        return known;
    }
    let found = lookup_lopdf_agl_glyph_uncached(name);
    MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if name.len() <= AGL_MEMO_MAX_NAME_BYTES && memo.len() < AGL_MEMO_MAX_NAMES {
            memo.insert(name.into(), found);
        }
    });
    found
}

fn lookup_lopdf_agl_glyph_uncached(name: &str) -> Option<char> {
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
    /// The glyphs have measurable advances but require a marked replacement.
    ActualTextOnly,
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

pub(super) struct DecodedGlyph {
    pub code: u32,
    pub advance: f64,
    pub text: Option<String>,
    pub from_encoding: bool,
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

    /// Converts a raw glyph advance into 1/1000-em units suitable for
    /// `PdfTextStyle.charWidths`.
    pub(super) fn em_advance(&self, advance: f64) -> Option<u16> {
        let em = match &self.metrics {
            ResolvedFontMetrics::Standard(_) | ResolvedFontMetrics::Type0CMap(_) => advance,
            ResolvedFontMetrics::Type3(metrics) => advance * metrics.font_matrix_x * 1000.0,
        };
        if !em.is_finite() || em < 0.0 {
            return None;
        }
        Some(em.round().clamp(0.0, 10_000.0) as u16)
    }

    pub(super) fn text_height_scale(&self, font_size: f64) -> Result<f64, Decline> {
        match &self.metrics {
            ResolvedFontMetrics::Standard(_) | ResolvedFontMetrics::Type0CMap(_) => Ok(font_size),
            ResolvedFontMetrics::Type3(metrics) => metrics.text_height_scale(font_size),
        }
    }

    /// Decodes a raw PDF show-string into measured glyphs,
    /// reusing `FontMetrics::{glyphs, width}` (or `Type0CMapFont::decode_glyphs`
    /// for vertical / embedded-CMap / predefined-CJK `Type0` fonts) and enforcing
    /// the page glyph budget. When `omit_unmapped` is `true`, reliably measurable
    /// glyphs without a Unicode mapping yield `text: None` instead of declining.
    pub(super) fn decode_codes(
        &self,
        bytes: &[u8],
        glyphs_left: &mut usize,
        omit_unmapped: bool,
    ) -> Result<Vec<DecodedGlyph>, Decline> {
        let measured = self.measure_glyphs(bytes, glyphs_left)?;
        let mut out = Vec::with_capacity(measured.len());
        for (code, cid, advance) in measured {
            let mut from_encoding = false;
            let text = match &self.unicode {
                FontUnicode::ActualTextOnly if !omit_unmapped => {
                    return Err(Decline::UnsupportedEncoding)
                }
                FontUnicode::ActualTextOnly => None,
                FontUnicode::Simple {
                    encoding,
                    to_unicode,
                } => {
                    let mut fallback = || {
                        from_encoding = true;
                        u8::try_from(code).ok().and_then(|b| encoding.decode(b))
                    };
                    match to_unicode {
                        Some(cmap) => cmap.lookup_or_else(code, fallback),
                        None => fallback(),
                    }
                    .map(Cow::into_owned)
                }
                FontUnicode::Type0ToUnicode { to_unicode } => {
                    to_unicode.lookup(code).map(Cow::into_owned)
                }
                FontUnicode::Type0CidUcs2 { collection } => collection.lookup_unicode(cid),
            };
            if text.is_none() && !omit_unmapped {
                return Err(Decline::UnmappedCharacterCode);
            }
            out.push(DecodedGlyph {
                code,
                advance,
                text,
                from_encoding,
            });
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
    remaining_font_program_bytes: usize,
    allow_unmapped_fonts: bool,
}

impl FontCache {
    pub(super) fn new(max_total_cmap_bytes: usize, allow_unmapped_fonts: bool) -> Self {
        Self {
            by_id: HashMap::new(),
            inline_count: 0,
            remaining_cmap_bytes: max_total_cmap_bytes,
            remaining_font_program_bytes: MAX_TOTAL_FONT_PROGRAM_BYTES,
            allow_unmapped_fonts,
        }
    }

    pub(super) fn resolve<S: ByteSource>(
        &mut self,
        pdf: &SourcePdf<S>,
        font_obj: &Object,
    ) -> Result<Rc<ResolvedFont>, Decline> {
        let (obj_id, _) =
            resolve_object(&pdf.document, font_obj).ok_or(Decline::UnsupportedFont)?;
        if let Some(cached) = obj_id.and_then(|id| self.by_id.get(&id)) {
            return Ok(Rc::clone(cached));
        }
        if self.by_id.len() + self.inline_count >= MAX_FONTS {
            return Err(Decline::BudgetExceeded);
        }
        let style_name = match obj_id {
            Some((number, generation)) => format!("f_{number}_{generation}"),
            None => {
                self.inline_count += 1;
                format!("f_inline_{}", self.inline_count)
            }
        };
        let resolved = resolve_font_uncached(
            pdf,
            font_obj,
            style_name,
            &mut self.remaining_cmap_bytes,
            &mut self.remaining_font_program_bytes,
        )?;
        if !self.allow_unmapped_fonts && matches!(resolved.unicode, FontUnicode::ActualTextOnly) {
            return Err(Decline::UnsupportedEncoding);
        }
        if let Some(id) = obj_id {
            self.by_id.insert(id, Rc::clone(&resolved));
        }
        Ok(resolved)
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
        || name.eq_ignore_ascii_case("EuclidSymbol")
        || name.starts_with("Symbol,")
        || name.starts_with("Symbol-")
        || name.starts_with("EuclidSymbol-")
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
    remaining_font_program_bytes: &mut usize,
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
                let standard = parse_font_metrics(document, font_obj)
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
                let collection = parse_cid_system_info_collection(document, descendant)?;
                if let ResolvedFontMetrics::Type0CMap(font) = &metrics {
                    if font
                        .predefined_collection()
                        .is_some_and(|expected| Some(expected) != collection)
                    {
                        return Err(Decline::UnsupportedEncoding);
                    }
                }
                let latin_override = (is_identity_h || is_identity_v)
                    && cid_subtype == Some(b"CIDFontType2")
                    && is_standard_latin_cid_override_name(base_font);
                match collection {
                    Some(collection) if !latin_override => FontUnicode::Type0CidUcs2 { collection },
                    _ => FontUnicode::ActualTextOnly,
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
            let metrics = super::metric_aliases::resolve_simple_font_metrics(
                document, font_obj, font_dict, subtype, base_font,
            )?;
            let to_unicode = load_to_unicode(pdf, font_dict, 1, remaining_cmap_bytes)?
                .filter(|cmap| !cmap.is_empty());
            let descriptor = font_dict
                .get(b"FontDescriptor")
                .ok()
                .and_then(|v| resolve_dict(document, v))
                .map(|(_, d)| d);
            let encoding = parse_simple_encoding(
                pdf,
                font_dict,
                descriptor,
                base_font,
                subtype,
                to_unicode.as_ref(),
                remaining_font_program_bytes,
            )?;
            let style = infer_font_style(document, descriptor, base_font, false);
            Ok(Rc::new(ResolvedFont {
                style_name,
                base_name,
                style,
                metrics: ResolvedFontMetrics::Standard(metrics),
                unicode: if to_unicode.is_none() && matches!(encoding, SimpleCodeTable::None) {
                    FontUnicode::ActualTextOnly
                } else {
                    FontUnicode::Simple {
                        encoding,
                        to_unicode,
                    }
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
    let mut unused_font_bytes = 0usize;
    let encoding = parse_simple_encoding(
        pdf,
        font_dict,
        descriptor,
        b"",
        b"Type3",
        to_unicode.as_ref(),
        &mut unused_font_bytes,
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

fn parse_simple_encoding<S: ByteSource>(
    pdf: &SourcePdf<S>,
    font_dict: &Dictionary,
    descriptor: Option<&Dictionary>,
    base_font: &[u8],
    subtype: &[u8],
    to_unicode: Option<&ToUnicodeCMap>,
    remaining_font_program_bytes: &mut usize,
) -> Result<SimpleCodeTable, Decline> {
    let document = &pdf.document;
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

    let mut absent_encoding_fallback = || -> Result<SimpleCodeTable, Decline> {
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
            if subtype == b"Type1" && has_type1_program {
                if let Some(desc) = descriptor {
                    if let Some(builtin) =
                        load_embedded_ps_builtin_encoding(pdf, desc, remaining_font_program_bytes)?
                    {
                        let (base, differences) =
                            resolve_builtin_to_base_or_map(builtin, |glyph_name, code| {
                                resolve_glyph_name_for_code(
                                    glyph_name,
                                    code,
                                    None,
                                    false,
                                    false,
                                    is_symbol_name,
                                )
                            });
                        if differences.is_empty() {
                            if let Some(base) = base {
                                return Ok(SimpleCodeTable::Base(base));
                            }
                        } else {
                            return Ok(SimpleCodeTable::Custom { base, differences });
                        }
                    }
                }
            }
            Ok(SimpleCodeTable::None)
        } else if let Some(base) =
            unambiguous_default_encoding(subtype, is_symbolic, is_nonsymbolic, is_symbol_font)
        {
            Ok(SimpleCodeTable::Base(base))
        } else {
            Ok(SimpleCodeTable::None)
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
            } else if type3 {
                Err(Decline::UnsupportedEncoding)
            } else {
                Ok(SimpleCodeTable::None)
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
                            None if has_to_unicode || !type3 => ExplicitBase::Unknown,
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

            let (mut base, explicit_base_for_identity, builtin_differences) = match explicit_base {
                ExplicitBase::Known(b) => (Some(b), Some(b), HashMap::new()),
                ExplicitBase::Unknown => (None, None, HashMap::new()),
                ExplicitBase::Absent => {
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
                    if implicit.is_none()
                        && !has_to_unicode
                        && subtype == b"Type1"
                        && has_type1_program
                    {
                        if let Some(desc) = descriptor {
                            if let Some(builtin) = load_embedded_ps_builtin_encoding(
                                pdf,
                                desc,
                                remaining_font_program_bytes,
                            )? {
                                let (builtin_base, builtin_map) =
                                    resolve_builtin_to_base_or_map(builtin, |glyph_name, code| {
                                        resolve_glyph_name_for_code(
                                            glyph_name,
                                            code,
                                            None,
                                            false,
                                            false,
                                            is_symbol_name,
                                        )
                                    });
                                (builtin_base, None, builtin_map)
                            } else {
                                (None, None, HashMap::new())
                            }
                        } else {
                            (None, None, HashMap::new())
                        }
                    } else {
                        (implicit, None, HashMap::new())
                    }
                }
            };

            let mut names = HashMap::new();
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
                            if let Ok(code) = u8::try_from(code) {
                                names.insert(code, glyph_name.as_slice());
                            }
                        }
                        _ => return Err(Decline::UnsupportedEncoding),
                    }
                }
            }
            if (type3 && has_to_unicode)
                || (!has_to_unicode && matches!(explicit_base, ExplicitBase::Unknown))
            {
                return Ok(SimpleCodeTable::None);
            }
            if type3 && base.is_none() && diff_items.is_none() {
                return Err(Decline::UnsupportedEncoding);
            }
            // A C-prefixed hexadecimal glyph selects hexadecimal numbers
            // for all C/c names in this encoding, including digit-only names.
            let hex_c = names.values().any(|name| {
                matches!(name, [b'C' | b'c', tail @ ..] if (2..=3).contains(&tail.len())
                    && tail.iter().all(u8::is_ascii_hexdigit)
                    && tail.iter().any(u8::is_ascii_alphabetic))
            });
            let mut differences = builtin_differences;
            for (code, name) in names {
                // In a Type 3 font .notdef masks the base mapping.
                if !type3 && name == b".notdef" {
                    continue;
                }
                differences.insert(
                    code,
                    resolve_glyph_name_for_code(
                        name,
                        code,
                        explicit_base_for_identity,
                        type3,
                        hex_c,
                        is_symbol_name,
                    ),
                );
            }
            if differences.is_empty() {
                if let Some(b) = base.take() {
                    return Ok(SimpleCodeTable::Base(b));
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
        char_widths: std::collections::BTreeMap::new(),
    }
}
