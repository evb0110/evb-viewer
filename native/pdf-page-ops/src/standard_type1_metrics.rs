//! Glyph advances of simple (single-byte) fonts for the split text filter.
//!
//! An explicit `/Widths` array is authoritative. Without one, an unembedded
//! Type 1 font naming one of the standard 14 fonts (ISO 32000-1 §9.6.2.2) is
//! measured from its AFM advances through the font's encoding. The advance
//! and encoding tables are adapted from Mozilla PDF.js (Copyright 2012 Mozilla Foundation)
//! (`vendor/pdfjs-dist`, `src/core/metrics.js` and `src/core/encodings.js`,
//! Apache-2.0).

use super::*;
use std::sync::OnceLock;

pub(crate) const COURIER_FONTS: [&[u8]; 4] = [
    b"Courier",
    b"Courier-Bold",
    b"Courier-Oblique",
    b"Courier-BoldOblique",
];

pub(crate) struct SimpleFontWidths {
    first_char: u8,
    /// `None` marks a code whose standard-font glyph has no known advance;
    /// showing it fails instead of guessing.
    widths: Vec<Option<f64>>,
    /// The width of a code outside `FirstChar..=LastChar`: the
    /// descriptor's MissingWidth, which the PDF specification defaults
    /// to zero and viewers lay such codes out with.
    missing_width: f64,
}

impl SimpleFontWidths {
    pub(super) fn width(&self, code: u16) -> Result<f64> {
        code.checked_sub(u16::from(self.first_char))
            .and_then(|index| self.widths.get(usize::from(index)))
            .map_or(Some(self.missing_width), |width| *width)
            .ok_or_else(|| {
                format!("overlay-text font has no width for character code {code}").into()
            })
    }
}

// ISO 32000-1 §7.3.9 treats a null dictionary value as an absent entry.
fn optional_font_entry<'a>(
    document: &'a Document,
    font: &'a Dictionary,
    key: &[u8],
) -> Result<Option<&'a Object>> {
    match font.get(key).ok().map(|value| document.resolved(value)) {
        None | Some(Ok(Object::Null)) => Ok(None),
        Some(value) => value.map(Some),
    }
}

pub(super) fn parse_simple_font_widths(
    document: &Document,
    font: &Dictionary,
) -> Result<SimpleFontWidths> {
    let widths = optional_font_entry(document, font, b"Widths");
    if matches!(widths, Ok(None)) {
        if let Some(widths) = standard_font_widths(document, font)? {
            return Ok(widths);
        }
    }
    let first_char = font
        .get(b"FirstChar")
        .ok()
        .and_then(|value| resolved_number(document, value))
        .filter(|value| value.fract().abs() <= f64::EPSILON)
        .map(|value| value as i64)
        .and_then(|value| u8::try_from(value).ok())
        .ok_or("overlay-text simple font has no valid FirstChar")?;
    let widths = widths
        .ok()
        .flatten()
        .and_then(|value| value.as_array().ok())
        .ok_or("overlay-text simple font has no measurable Widths")?
        .iter()
        .map(|value| {
            resolved_number(document, value)
                .map(Some)
                .ok_or_else(|| "overlay-text simple font contains a non-numeric width".into())
        })
        .collect::<Result<Vec<_>>>()?;
    if widths.is_empty() {
        return Err("overlay-text simple font has an empty Widths array".into());
    }
    let missing_width = font
        .get(b"FontDescriptor")
        .ok()
        .and_then(|value| resolved_dictionary(document, value))
        .and_then(|descriptor| dictionary_number(document, descriptor, b"MissingWidth"))
        .unwrap_or(0.0);
    Ok(SimpleFontWidths {
        first_char,
        widths,
        missing_width,
    })
}

/// A standard face's glyph names, sorted for lookup, each with the index of
/// its first occurrence in the AFM-order list its widths follow.
type GlyphIndex = Vec<(&'static [u8], usize)>;

fn glyph_index(cell: &'static OnceLock<GlyphIndex>, glyphs: &'static str) -> &'static GlyphIndex {
    cell.get_or_init(|| {
        let mut index = glyphs
            .split_ascii_whitespace()
            .enumerate()
            .map(|(position, name)| (name.as_bytes(), position))
            .collect::<Vec<_>>();
        index.sort_unstable();
        index.dedup_by_key(|(name, _)| *name);
        index
    })
}

/// The base encodings a standard face's codes resolve through, in the order
/// of each face's row of cached widths.
#[derive(Clone, Copy)]
enum BaseEncoding {
    Builtin,
    Standard,
    WinAnsi,
    MacRoman,
    MacExpert,
}

/// Each face's code widths for each base encoding, before `/Differences`.
type BaseWidths = [OnceLock<[Option<f64>; 256]>; 5];

struct StandardFace {
    glyphs: &'static GlyphIndex,
    widths: &'static [u16],
    builtin_encoding: &'static str,
    symbolic: bool,
    base_widths: &'static BaseWidths,
}

impl StandardFace {
    fn width(&self, glyph: &[u8]) -> Option<f64> {
        let at = self
            .glyphs
            .binary_search_by_key(&glyph, |&(name, _)| name)
            .ok()?;
        Some(f64::from(self.widths[self.glyphs[at].1]))
    }

    fn base_widths(&self, base: BaseEncoding) -> &'static [Option<f64>; 256] {
        self.base_widths[base as usize].get_or_init(|| {
            let table = match base {
                BaseEncoding::Builtin => self.builtin_encoding,
                BaseEncoding::Standard => STANDARD_ENCODING,
                BaseEncoding::WinAnsi => WIN_ANSI_ENCODING,
                BaseEncoding::MacRoman => MAC_ROMAN_ENCODING,
                BaseEncoding::MacExpert => "",
            };
            let mut widths = [None; 256];
            for (width, glyph) in widths.iter_mut().zip(table.split_ascii_whitespace()) {
                *width = self.width(glyph.as_bytes());
            }
            widths
        })
    }
}

fn standard_face(base_font: &[u8]) -> Option<StandardFace> {
    static LATIN: OnceLock<GlyphIndex> = OnceLock::new();
    static SYMBOL: OnceLock<GlyphIndex> = OnceLock::new();
    static DINGBATS: OnceLock<GlyphIndex> = OnceLock::new();
    static BASE_WIDTHS: [BaseWidths; 10] = [const { [const { OnceLock::new() }; 5] }; 10];
    let latin = |face: usize, widths: &'static [u16]| StandardFace {
        glyphs: glyph_index(&LATIN, LATIN_GLYPHS),
        widths,
        builtin_encoding: STANDARD_ENCODING,
        symbolic: false,
        base_widths: &BASE_WIDTHS[face],
    };
    Some(match base_font {
        b"Helvetica" => latin(0, &HELVETICA),
        b"Helvetica-Bold" => latin(1, &HELVETICA_BOLD),
        b"Helvetica-Oblique" => latin(2, &HELVETICA_OBLIQUE),
        b"Helvetica-BoldOblique" => latin(3, &HELVETICA_BOLD_OBLIQUE),
        b"Times-Roman" => latin(4, &TIMES_ROMAN),
        b"Times-Bold" => latin(5, &TIMES_BOLD),
        b"Times-Italic" => latin(6, &TIMES_ITALIC),
        b"Times-BoldItalic" => latin(7, &TIMES_BOLD_ITALIC),
        b"Symbol" => StandardFace {
            glyphs: glyph_index(&SYMBOL, SYMBOL_GLYPHS),
            widths: &SYMBOL_WIDTHS,
            builtin_encoding: SYMBOL_ENCODING,
            symbolic: true,
            base_widths: &BASE_WIDTHS[8],
        },
        b"ZapfDingbats" => StandardFace {
            glyphs: glyph_index(&DINGBATS, DINGBATS_GLYPHS),
            widths: &DINGBATS_WIDTHS,
            builtin_encoding: DINGBATS_ENCODING,
            symbolic: true,
            base_widths: &BASE_WIDTHS[9],
        },
        _ => return None,
    })
}

const MALFORMED: &str = "overlay-text standard font has a malformed Encoding";

/// Measures a simple font without `/Widths` when it is an unembedded Type 1
/// standard 14 font. `None` leaves any other font to the explicit-width path,
/// which rejects it.
fn standard_font_widths(
    document: &Document,
    font: &Dictionary,
) -> Result<Option<SimpleFontWidths>> {
    let name = |key: &[u8]| {
        font.get(key)
            .ok()
            .and_then(|value| resolved_name(document, value))
    };
    let (Some(b"Type1"), Some(base_font)) = (name(b"Subtype"), name(b"BaseFont")) else {
        return Ok(None);
    };
    let descriptor = match optional_font_entry(document, font, b"FontDescriptor") {
        Ok(None) => None,
        Ok(Some(Object::Dictionary(descriptor))) => Some(descriptor),
        _ => return Ok(None),
    };
    if descriptor.is_some_and(|descriptor| {
        [&b"FontFile"[..], b"FontFile2", b"FontFile3"]
            .iter()
            .any(|key| descriptor.has(key))
    }) {
        return Ok(None);
    }
    let courier = COURIER_FONTS.contains(&base_font);
    let face = standard_face(base_font);
    let encoding = optional_font_entry(document, font, b"Encoding");
    if (courier || face.as_ref().is_some_and(|face| !face.symbolic))
        && matches!(encoding, Ok(None))
        && descriptor
            .and_then(|descriptor| descriptor.get(b"Flags").ok())
            .and_then(|flags| document.resolved(flags).ok())
            .is_some_and(|flags| matches!(flags, Object::Integer(flags) if flags & 4 != 0))
    {
        return Err("overlay-text symbolic Latin standard font has no explicit Encoding".into());
    }
    if courier {
        return Ok(Some(courier_widths()));
    }
    let Some(face) = face else {
        return Ok(None);
    };
    let (base, differences) = match encoding.map_err(|_| MALFORMED)? {
        None => (None, None),
        Some(Object::Name(name)) => (Some(name.as_slice()), None),
        Some(Object::Dictionary(encoding)) => (
            encoding
                .get(b"BaseEncoding")
                .ok()
                .map(|value| resolved_name(document, value).ok_or(MALFORMED))
                .transpose()?,
            encoding
                .get(b"Differences")
                .ok()
                .map(|value| {
                    resolved_array(document, value)
                        .map(Vec::as_slice)
                        .ok_or(MALFORMED)
                })
                .transpose()?,
        ),
        Some(_) => return Err(MALFORMED.into()),
    };
    encoded_widths(document, &face, base, differences).map(Some)
}

fn courier_widths() -> SimpleFontWidths {
    // Every Courier glyph, .notdef included, advances 600 units.
    SimpleFontWidths {
        first_char: 0,
        widths: vec![Some(600.0); 256],
        missing_width: 0.0,
    }
}

/// Measure an already resolved standard face without copying PDF objects.
/// The caller decides which names may substitute for a standard font.
pub(crate) fn standard_font_advances(
    document: &Document,
    name: &[u8],
    base: Option<&[u8]>,
    differences: Option<&[Object]>,
) -> Result<SimpleFontWidths> {
    if COURIER_FONTS.contains(&name) {
        return Ok(courier_widths());
    }
    let face = standard_face(name).ok_or("unknown standard font")?;
    encoded_widths(document, &face, base, differences)
}

/// Resolve each code's glyph (ISO 32000-1 §9.6.6). Like PDF.js and PDFium,
/// Symbol and ZapfDingbats ignore named bases and use the built-in encoding.
fn encoded_widths(
    document: &Document,
    face: &StandardFace,
    base: Option<&[u8]>,
    differences: Option<&[Object]>,
) -> Result<SimpleFontWidths> {
    let base = match base {
        None => BaseEncoding::Builtin,
        Some(b"StandardEncoding" | b"WinAnsiEncoding" | b"MacRomanEncoding") if face.symbolic => {
            BaseEncoding::Builtin
        }
        Some(b"StandardEncoding") => BaseEncoding::Standard,
        Some(b"WinAnsiEncoding") => BaseEncoding::WinAnsi,
        Some(b"MacRomanEncoding") => BaseEncoding::MacRoman,
        Some(b"MacExpertEncoding") => BaseEncoding::MacExpert,
        Some(name) => {
            return Err(format!(
                "overlay-text cannot measure standard font encoding /{}",
                String::from_utf8_lossy(name)
            )
            .into())
        }
    };
    let mut widths = face.base_widths(base).to_vec();
    let mut code = None;
    for entry in differences.into_iter().flatten() {
        match document.resolved(entry).map_err(|_| MALFORMED)? {
            Object::Integer(next) => code = Some(usize::try_from(*next).map_err(|_| MALFORMED)?),
            Object::Name(glyph) => {
                let current: usize = code.ok_or(MALFORMED)?;
                if let Some(slot) = widths.get_mut(current) {
                    *slot = face.width(glyph);
                }
                code = Some(current.saturating_add(1));
            }
            _ => return Err(MALFORMED.into()),
        }
    }
    Ok(SimpleFontWidths {
        first_char: 0,
        widths,
        missing_width: 0.0,
    })
}

const fn token_count(text: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut index, mut count, mut in_token) = (0, 0, false);
    while index < bytes.len() {
        let separator = bytes[index].is_ascii_whitespace();
        if !separator && !in_token {
            count += 1;
        }
        in_token = !separator;
        index += 1;
    }
    count
}

const _: () = {
    assert!(token_count(LATIN_GLYPHS) == HELVETICA.len());
    assert!(token_count(SYMBOL_GLYPHS) == SYMBOL_WIDTHS.len());
    assert!(token_count(DINGBATS_GLYPHS) == DINGBATS_WIDTHS.len());
    assert!(token_count(STANDARD_ENCODING) == 256);
    assert!(token_count(WIN_ANSI_ENCODING) == 256);
    assert!(token_count(MAC_ROMAN_ENCODING) == 256);
    assert!(token_count(SYMBOL_ENCODING) == 256);
    assert!(token_count(DINGBATS_ENCODING) == 256);
};

// AFM glyph names sorted by byte, each face's advances in the same order, and
// 256-code encodings with `.notdef` for unencoded codes.
const LATIN_GLYPHS: &str = "\
    A AE Aacute Abreve Acircumflex Adieresis Agrave Amacron Aogonek Aring Atilde B C Cacute \
    Ccaron Ccedilla D Dcaron Dcroat Delta E Eacute Ecaron Ecircumflex Edieresis Edotaccent \
    Egrave Emacron Eogonek Eth Euro F G Gbreve Gcommaaccent H I Iacute Icircumflex Idieresis \
    Idotaccent Igrave Imacron Iogonek J K Kcommaaccent L Lacute Lcaron Lcommaaccent Lslash M N \
    Nacute Ncaron Ncommaaccent Ntilde O OE Oacute Ocircumflex Odieresis Ograve Ohungarumlaut \
    Omacron Oslash Otilde P Q R Racute Rcaron Rcommaaccent S Sacute Scaron Scedilla \
    Scommaaccent T Tcaron Tcommaaccent Thorn U Uacute Ucircumflex Udieresis Ugrave \
    Uhungarumlaut Umacron Uogonek Uring V W X Y Yacute Ydieresis Z Zacute Zcaron Zdotaccent a \
    aacute abreve acircumflex acute adieresis ae agrave amacron ampersand aogonek aring \
    asciicircum asciitilde asterisk at atilde b backslash bar braceleft braceright bracketleft \
    bracketright breve brokenbar bullet c cacute caron ccaron ccedilla cedilla cent circumflex \
    colon comma commaaccent copyright currency d dagger daggerdbl dcaron dcroat degree \
    dieresis divide dollar dotaccent dotlessi e eacute ecaron ecircumflex edieresis edotaccent \
    egrave eight ellipsis emacron emdash endash eogonek equal eth exclam exclamdown f fi five \
    fl florin four fraction g gbreve gcommaaccent germandbls grave greater greaterequal \
    guillemotleft guillemotright guilsinglleft guilsinglright h hungarumlaut hyphen i iacute \
    icircumflex idieresis igrave imacron iogonek j k kcommaaccent l lacute lcaron lcommaaccent \
    less lessequal logicalnot lozenge lslash m macron minus mu multiply n nacute ncaron \
    ncommaaccent nine notequal ntilde numbersign o oacute ocircumflex odieresis oe ogonek \
    ograve ohungarumlaut omacron one onehalf onequarter onesuperior ordfeminine ordmasculine \
    oslash otilde p paragraph parenleft parenright partialdiff percent period periodcentered \
    perthousand plus plusminus q question questiondown quotedbl quotedblbase quotedblleft \
    quotedblright quoteleft quoteright quotesinglbase quotesingle r racute radical rcaron \
    rcommaaccent registered ring s sacute scaron scedilla scommaaccent section semicolon seven \
    six slash space sterling summation t tcaron tcommaaccent thorn three threequarters \
    threesuperior tilde trademark two twosuperior u uacute ucircumflex udieresis ugrave \
    uhungarumlaut umacron underscore uogonek uring v w x y yacute ydieresis yen z zacute \
    zcaron zdotaccent zero";
const HELVETICA: [u16; 315] = [
    667, 1000, 667, 667, 667, 667, 667, 667, 667, 667, 667, 667, 722, 722, 722, 722, 722, 722, 722,
    612, 667, 667, 667, 667, 667, 667, 667, 667, 667, 722, 556, 611, 778, 778, 778, 722, 278, 278,
    278, 278, 278, 278, 278, 278, 500, 667, 667, 556, 556, 556, 556, 556, 833, 722, 722, 722, 722,
    722, 778, 1000, 778, 778, 778, 778, 778, 778, 778, 778, 667, 778, 722, 722, 722, 722, 667, 667,
    667, 667, 667, 611, 611, 611, 667, 722, 722, 722, 722, 722, 722, 722, 722, 722, 667, 944, 667,
    667, 667, 667, 611, 611, 611, 611, 556, 556, 556, 556, 333, 556, 889, 556, 556, 667, 556, 556,
    469, 584, 389, 1015, 556, 556, 278, 260, 334, 334, 278, 278, 333, 260, 350, 500, 500, 333, 500,
    500, 333, 556, 333, 278, 278, 250, 737, 556, 556, 556, 556, 643, 556, 400, 333, 584, 556, 333,
    278, 556, 556, 556, 556, 556, 556, 556, 556, 1000, 556, 1000, 556, 556, 584, 556, 278, 333,
    278, 500, 556, 500, 556, 556, 167, 556, 556, 556, 611, 333, 584, 549, 556, 556, 333, 333, 556,
    333, 333, 222, 278, 278, 278, 278, 278, 222, 222, 500, 500, 222, 222, 299, 222, 584, 549, 584,
    471, 222, 833, 333, 584, 556, 584, 556, 556, 556, 556, 556, 549, 556, 556, 556, 556, 556, 556,
    944, 333, 556, 556, 556, 556, 834, 834, 333, 370, 365, 611, 556, 556, 537, 333, 333, 476, 889,
    278, 278, 1000, 584, 584, 556, 556, 611, 355, 333, 333, 333, 222, 222, 222, 191, 333, 333, 453,
    333, 333, 737, 333, 500, 500, 500, 500, 500, 556, 278, 556, 556, 278, 278, 556, 600, 278, 317,
    278, 556, 556, 834, 333, 333, 1000, 556, 333, 556, 556, 556, 556, 556, 556, 556, 556, 556, 556,
    500, 722, 500, 500, 500, 500, 556, 500, 500, 500, 500, 556,
];
const HELVETICA_BOLD: [u16; 315] = [
    722, 1000, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722,
    612, 667, 667, 667, 667, 667, 667, 667, 667, 667, 722, 556, 611, 778, 778, 778, 722, 278, 278,
    278, 278, 278, 278, 278, 278, 556, 722, 722, 611, 611, 611, 611, 611, 833, 722, 722, 722, 722,
    722, 778, 1000, 778, 778, 778, 778, 778, 778, 778, 778, 667, 778, 722, 722, 722, 722, 667, 667,
    667, 667, 667, 611, 611, 611, 667, 722, 722, 722, 722, 722, 722, 722, 722, 722, 667, 944, 667,
    667, 667, 667, 611, 611, 611, 611, 556, 556, 556, 556, 333, 556, 889, 556, 556, 722, 556, 556,
    584, 584, 389, 975, 556, 611, 278, 280, 389, 389, 333, 333, 333, 280, 350, 556, 556, 333, 556,
    556, 333, 556, 333, 333, 278, 250, 737, 556, 611, 556, 556, 743, 611, 400, 333, 584, 556, 333,
    278, 556, 556, 556, 556, 556, 556, 556, 556, 1000, 556, 1000, 556, 556, 584, 611, 333, 333,
    333, 611, 556, 611, 556, 556, 167, 611, 611, 611, 611, 333, 584, 549, 556, 556, 333, 333, 611,
    333, 333, 278, 278, 278, 278, 278, 278, 278, 278, 556, 556, 278, 278, 400, 278, 584, 549, 584,
    494, 278, 889, 333, 584, 611, 584, 611, 611, 611, 611, 556, 549, 611, 556, 611, 611, 611, 611,
    944, 333, 611, 611, 611, 556, 834, 834, 333, 370, 365, 611, 611, 611, 556, 333, 333, 494, 889,
    278, 278, 1000, 584, 584, 611, 611, 611, 474, 500, 500, 500, 278, 278, 278, 238, 389, 389, 549,
    389, 389, 737, 333, 556, 556, 556, 556, 556, 556, 333, 556, 556, 278, 278, 556, 600, 333, 389,
    333, 611, 556, 834, 333, 333, 1000, 556, 333, 611, 611, 611, 611, 611, 611, 611, 556, 611, 611,
    556, 778, 556, 556, 556, 556, 556, 500, 500, 500, 500, 556,
];
const HELVETICA_OBLIQUE: [u16; 315] = [
    667, 1000, 667, 667, 667, 667, 667, 667, 667, 667, 667, 667, 722, 722, 722, 722, 722, 722, 722,
    612, 667, 667, 667, 667, 667, 667, 667, 667, 667, 722, 556, 611, 778, 778, 778, 722, 278, 278,
    278, 278, 278, 278, 278, 278, 500, 667, 667, 556, 556, 556, 556, 556, 833, 722, 722, 722, 722,
    722, 778, 1000, 778, 778, 778, 778, 778, 778, 778, 778, 667, 778, 722, 722, 722, 722, 667, 667,
    667, 667, 667, 611, 611, 611, 667, 722, 722, 722, 722, 722, 722, 722, 722, 722, 667, 944, 667,
    667, 667, 667, 611, 611, 611, 611, 556, 556, 556, 556, 333, 556, 889, 556, 556, 667, 556, 556,
    469, 584, 389, 1015, 556, 556, 278, 260, 334, 334, 278, 278, 333, 260, 350, 500, 500, 333, 500,
    500, 333, 556, 333, 278, 278, 250, 737, 556, 556, 556, 556, 643, 556, 400, 333, 584, 556, 333,
    278, 556, 556, 556, 556, 556, 556, 556, 556, 1000, 556, 1000, 556, 556, 584, 556, 278, 333,
    278, 500, 556, 500, 556, 556, 167, 556, 556, 556, 611, 333, 584, 549, 556, 556, 333, 333, 556,
    333, 333, 222, 278, 278, 278, 278, 278, 222, 222, 500, 500, 222, 222, 299, 222, 584, 549, 584,
    471, 222, 833, 333, 584, 556, 584, 556, 556, 556, 556, 556, 549, 556, 556, 556, 556, 556, 556,
    944, 333, 556, 556, 556, 556, 834, 834, 333, 370, 365, 611, 556, 556, 537, 333, 333, 476, 889,
    278, 278, 1000, 584, 584, 556, 556, 611, 355, 333, 333, 333, 222, 222, 222, 191, 333, 333, 453,
    333, 333, 737, 333, 500, 500, 500, 500, 500, 556, 278, 556, 556, 278, 278, 556, 600, 278, 317,
    278, 556, 556, 834, 333, 333, 1000, 556, 333, 556, 556, 556, 556, 556, 556, 556, 556, 556, 556,
    500, 722, 500, 500, 500, 500, 556, 500, 500, 500, 500, 556,
];
const HELVETICA_BOLD_OBLIQUE: [u16; 315] = [
    722, 1000, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722,
    612, 667, 667, 667, 667, 667, 667, 667, 667, 667, 722, 556, 611, 778, 778, 778, 722, 278, 278,
    278, 278, 278, 278, 278, 278, 556, 722, 722, 611, 611, 611, 611, 611, 833, 722, 722, 722, 722,
    722, 778, 1000, 778, 778, 778, 778, 778, 778, 778, 778, 667, 778, 722, 722, 722, 722, 667, 667,
    667, 667, 667, 611, 611, 611, 667, 722, 722, 722, 722, 722, 722, 722, 722, 722, 667, 944, 667,
    667, 667, 667, 611, 611, 611, 611, 556, 556, 556, 556, 333, 556, 889, 556, 556, 722, 556, 556,
    584, 584, 389, 975, 556, 611, 278, 280, 389, 389, 333, 333, 333, 280, 350, 556, 556, 333, 556,
    556, 333, 556, 333, 333, 278, 250, 737, 556, 611, 556, 556, 743, 611, 400, 333, 584, 556, 333,
    278, 556, 556, 556, 556, 556, 556, 556, 556, 1000, 556, 1000, 556, 556, 584, 611, 333, 333,
    333, 611, 556, 611, 556, 556, 167, 611, 611, 611, 611, 333, 584, 549, 556, 556, 333, 333, 611,
    333, 333, 278, 278, 278, 278, 278, 278, 278, 278, 556, 556, 278, 278, 400, 278, 584, 549, 584,
    494, 278, 889, 333, 584, 611, 584, 611, 611, 611, 611, 556, 549, 611, 556, 611, 611, 611, 611,
    944, 333, 611, 611, 611, 556, 834, 834, 333, 370, 365, 611, 611, 611, 556, 333, 333, 494, 889,
    278, 278, 1000, 584, 584, 611, 611, 611, 474, 500, 500, 500, 278, 278, 278, 238, 389, 389, 549,
    389, 389, 737, 333, 556, 556, 556, 556, 556, 556, 333, 556, 556, 278, 278, 556, 600, 333, 389,
    333, 611, 556, 834, 333, 333, 1000, 556, 333, 611, 611, 611, 611, 611, 611, 611, 556, 611, 611,
    556, 778, 556, 556, 556, 556, 556, 500, 500, 500, 500, 556,
];
const TIMES_ROMAN: [u16; 315] = [
    722, 889, 722, 722, 722, 722, 722, 722, 722, 722, 722, 667, 667, 667, 667, 667, 722, 722, 722,
    612, 611, 611, 611, 611, 611, 611, 611, 611, 611, 722, 500, 556, 722, 722, 722, 722, 333, 333,
    333, 333, 333, 333, 333, 333, 389, 722, 722, 611, 611, 611, 611, 611, 889, 722, 722, 722, 722,
    722, 722, 889, 722, 722, 722, 722, 722, 722, 722, 722, 556, 722, 667, 667, 667, 667, 556, 556,
    556, 556, 556, 611, 611, 611, 556, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 944, 722,
    722, 722, 722, 611, 611, 611, 611, 444, 444, 444, 444, 333, 444, 667, 444, 444, 778, 444, 444,
    469, 541, 500, 921, 444, 500, 278, 200, 480, 480, 333, 333, 333, 200, 350, 444, 444, 333, 444,
    444, 333, 500, 333, 278, 250, 250, 760, 500, 500, 500, 500, 588, 500, 400, 333, 564, 500, 333,
    278, 444, 444, 444, 444, 444, 444, 444, 500, 1000, 444, 1000, 500, 444, 564, 500, 333, 333,
    333, 556, 500, 556, 500, 500, 167, 500, 500, 500, 500, 333, 564, 549, 500, 500, 333, 333, 500,
    333, 333, 278, 278, 278, 278, 278, 278, 278, 278, 500, 500, 278, 278, 344, 278, 564, 549, 564,
    471, 278, 778, 333, 564, 500, 564, 500, 500, 500, 500, 500, 549, 500, 500, 500, 500, 500, 500,
    722, 333, 500, 500, 500, 500, 750, 750, 300, 276, 310, 500, 500, 500, 453, 333, 333, 476, 833,
    250, 250, 1000, 564, 564, 500, 444, 444, 408, 444, 444, 444, 333, 333, 333, 180, 333, 333, 453,
    333, 333, 760, 333, 389, 389, 389, 389, 389, 500, 278, 500, 500, 278, 250, 500, 600, 278, 326,
    278, 500, 500, 750, 300, 333, 980, 500, 300, 500, 500, 500, 500, 500, 500, 500, 500, 500, 500,
    500, 722, 500, 500, 500, 500, 500, 444, 444, 444, 444, 500,
];
const TIMES_BOLD: [u16; 315] = [
    722, 1000, 722, 722, 722, 722, 722, 722, 722, 722, 722, 667, 722, 722, 722, 722, 722, 722, 722,
    612, 667, 667, 667, 667, 667, 667, 667, 667, 667, 722, 500, 611, 778, 778, 778, 778, 389, 389,
    389, 389, 389, 389, 389, 389, 500, 778, 778, 667, 667, 667, 667, 667, 944, 722, 722, 722, 722,
    722, 778, 1000, 778, 778, 778, 778, 778, 778, 778, 778, 611, 778, 722, 722, 722, 722, 556, 556,
    556, 556, 556, 667, 667, 667, 611, 722, 722, 722, 722, 722, 722, 722, 722, 722, 722, 1000, 722,
    722, 722, 722, 667, 667, 667, 667, 500, 500, 500, 500, 333, 500, 722, 500, 500, 833, 500, 500,
    581, 520, 500, 930, 500, 556, 278, 220, 394, 394, 333, 333, 333, 220, 350, 444, 444, 333, 444,
    444, 333, 500, 333, 333, 250, 250, 747, 500, 556, 500, 500, 672, 556, 400, 333, 570, 500, 333,
    278, 444, 444, 444, 444, 444, 444, 444, 500, 1000, 444, 1000, 500, 444, 570, 500, 333, 333,
    333, 556, 500, 556, 500, 500, 167, 500, 500, 500, 556, 333, 570, 549, 500, 500, 333, 333, 556,
    333, 333, 278, 278, 278, 278, 278, 278, 278, 333, 556, 556, 278, 278, 394, 278, 570, 549, 570,
    494, 278, 833, 333, 570, 556, 570, 556, 556, 556, 556, 500, 549, 556, 500, 500, 500, 500, 500,
    722, 333, 500, 500, 500, 500, 750, 750, 300, 300, 330, 500, 500, 556, 540, 333, 333, 494, 1000,
    250, 250, 1000, 570, 570, 556, 500, 500, 555, 500, 500, 500, 333, 333, 333, 278, 444, 444, 549,
    444, 444, 747, 333, 389, 389, 389, 389, 389, 500, 333, 500, 500, 278, 250, 500, 600, 333, 416,
    333, 556, 500, 750, 300, 333, 1000, 500, 300, 556, 556, 556, 556, 556, 556, 556, 500, 556, 556,
    500, 722, 500, 500, 500, 500, 500, 444, 444, 444, 444, 500,
];
const TIMES_ITALIC: [u16; 315] = [
    611, 889, 611, 611, 611, 611, 611, 611, 611, 611, 611, 611, 667, 667, 667, 667, 722, 722, 722,
    612, 611, 611, 611, 611, 611, 611, 611, 611, 611, 722, 500, 611, 722, 722, 722, 722, 333, 333,
    333, 333, 333, 333, 333, 333, 444, 667, 667, 556, 556, 611, 556, 556, 833, 667, 667, 667, 667,
    667, 722, 944, 722, 722, 722, 722, 722, 722, 722, 722, 611, 722, 611, 611, 611, 611, 500, 500,
    500, 500, 500, 556, 556, 556, 611, 722, 722, 722, 722, 722, 722, 722, 722, 722, 611, 833, 611,
    556, 556, 556, 556, 556, 556, 556, 500, 500, 500, 500, 333, 500, 667, 500, 500, 778, 500, 500,
    422, 541, 500, 920, 500, 500, 278, 275, 400, 400, 389, 389, 333, 275, 350, 444, 444, 333, 444,
    444, 333, 500, 333, 333, 250, 250, 760, 500, 500, 500, 500, 544, 500, 400, 333, 675, 500, 333,
    278, 444, 444, 444, 444, 444, 444, 444, 500, 889, 444, 889, 500, 444, 675, 500, 333, 389, 278,
    500, 500, 500, 500, 500, 167, 500, 500, 500, 500, 333, 675, 549, 500, 500, 333, 333, 500, 333,
    333, 278, 278, 278, 278, 278, 278, 278, 278, 444, 444, 278, 278, 300, 278, 675, 549, 675, 471,
    278, 722, 333, 675, 500, 675, 500, 500, 500, 500, 500, 549, 500, 500, 500, 500, 500, 500, 667,
    333, 500, 500, 500, 500, 750, 750, 300, 276, 310, 500, 500, 500, 523, 333, 333, 476, 833, 250,
    250, 1000, 675, 675, 500, 500, 500, 420, 556, 556, 556, 333, 333, 333, 214, 389, 389, 453, 389,
    389, 760, 333, 389, 389, 389, 389, 389, 500, 333, 500, 500, 278, 250, 500, 600, 278, 300, 278,
    500, 500, 750, 300, 333, 980, 500, 300, 500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 444,
    667, 444, 444, 444, 444, 500, 389, 389, 389, 389, 500,
];
const TIMES_BOLD_ITALIC: [u16; 315] = [
    667, 944, 667, 667, 667, 667, 667, 667, 667, 667, 667, 667, 667, 667, 667, 667, 722, 722, 722,
    612, 667, 667, 667, 667, 667, 667, 667, 667, 667, 722, 500, 667, 722, 722, 722, 778, 389, 389,
    389, 389, 389, 389, 389, 389, 500, 667, 667, 611, 611, 611, 611, 611, 889, 722, 722, 722, 722,
    722, 722, 944, 722, 722, 722, 722, 722, 722, 722, 722, 611, 722, 667, 667, 667, 667, 556, 556,
    556, 556, 556, 611, 611, 611, 611, 722, 722, 722, 722, 722, 722, 722, 722, 722, 667, 889, 667,
    611, 611, 611, 611, 611, 611, 611, 500, 500, 500, 500, 333, 500, 722, 500, 500, 778, 500, 500,
    570, 570, 500, 832, 500, 500, 278, 220, 348, 348, 333, 333, 333, 220, 350, 444, 444, 333, 444,
    444, 333, 500, 333, 333, 250, 250, 747, 500, 500, 500, 500, 608, 500, 400, 333, 570, 500, 333,
    278, 444, 444, 444, 444, 444, 444, 444, 500, 1000, 444, 1000, 500, 444, 570, 500, 389, 389,
    333, 556, 500, 556, 500, 500, 167, 500, 500, 500, 500, 333, 570, 549, 500, 500, 333, 333, 556,
    333, 333, 278, 278, 278, 278, 278, 278, 278, 278, 500, 500, 278, 278, 382, 278, 570, 549, 606,
    494, 278, 778, 333, 606, 576, 570, 556, 556, 556, 556, 500, 549, 556, 500, 500, 500, 500, 500,
    722, 333, 500, 500, 500, 500, 750, 750, 300, 266, 300, 500, 500, 500, 500, 333, 333, 494, 833,
    250, 250, 1000, 570, 570, 500, 500, 500, 555, 500, 500, 500, 333, 333, 333, 278, 389, 389, 549,
    389, 389, 747, 333, 389, 389, 389, 389, 389, 500, 333, 500, 500, 278, 250, 500, 600, 278, 366,
    278, 500, 500, 750, 300, 333, 1000, 500, 300, 556, 556, 556, 556, 556, 556, 556, 500, 556, 556,
    444, 667, 500, 444, 444, 444, 500, 389, 389, 389, 389, 500,
];
const SYMBOL_GLYPHS: &str = "\
    Alpha Beta Chi Delta Epsilon Eta Euro Gamma Ifraktur Iota Kappa Lambda Mu Nu Omega Omicron \
    Phi Pi Psi Rfraktur Rho Sigma Tau Theta Upsilon Upsilon1 Xi Zeta aleph alpha ampersand \
    angle angleleft angleright apple approxequal arrowboth arrowdblboth arrowdbldown \
    arrowdblleft arrowdblright arrowdblup arrowdown arrowhorizex arrowleft arrowright arrowup \
    arrowvertex asteriskmath bar beta braceex braceleft braceleftbt braceleftmid bracelefttp \
    braceright bracerightbt bracerightmid bracerighttp bracketleft bracketleftbt bracketleftex \
    bracketlefttp bracketright bracketrightbt bracketrightex bracketrighttp bullet \
    carriagereturn chi circlemultiply circleplus club colon comma congruent copyrightsans \
    copyrightserif degree delta diamond divide dotmath eight element ellipsis emptyset epsilon \
    equal equivalence eta exclam existential five florin four fraction gamma gradient greater \
    greaterequal heart infinity integral integralbt integralex integraltp intersection iota \
    kappa lambda less lessequal logicaland logicalnot logicalor lozenge minus minute mu \
    multiply nine notelement notequal notsubset nu numbersign omega omega1 omicron one \
    parenleft parenleftbt parenleftex parenlefttp parenright parenrightbt parenrightex \
    parenrighttp partialdiff percent period perpendicular phi phi1 pi plus plusminus product \
    propersubset propersuperset proportional psi question radical radicalex reflexsubset \
    reflexsuperset registersans registerserif rho second semicolon seven sigma sigma1 similar \
    six slash space spade suchthat summation tau therefore theta theta1 three trademarksans \
    trademarkserif two underscore union universal upsilon weierstrass xi zero zeta";
const SYMBOL_WIDTHS: [u16; 190] = [
    722, 667, 722, 612, 611, 722, 750, 603, 686, 333, 722, 686, 889, 722, 768, 722, 763, 768, 795,
    795, 556, 592, 611, 741, 690, 620, 645, 611, 823, 631, 778, 768, 329, 329, 790, 549, 1042,
    1042, 603, 987, 987, 603, 603, 1000, 987, 987, 603, 603, 500, 200, 549, 494, 480, 494, 494,
    494, 480, 494, 494, 494, 333, 384, 384, 384, 333, 384, 384, 384, 460, 658, 549, 768, 768, 753,
    278, 250, 549, 790, 790, 400, 494, 753, 549, 250, 500, 713, 1000, 823, 439, 549, 549, 603, 333,
    549, 500, 500, 500, 167, 411, 713, 549, 549, 753, 713, 274, 686, 686, 686, 768, 329, 549, 549,
    549, 549, 603, 713, 603, 494, 549, 247, 576, 549, 500, 713, 549, 713, 521, 500, 686, 713, 549,
    500, 333, 384, 384, 384, 333, 384, 384, 384, 494, 833, 250, 658, 521, 603, 549, 549, 549, 823,
    713, 713, 713, 686, 444, 549, 500, 713, 713, 790, 790, 549, 411, 278, 500, 603, 439, 549, 500,
    278, 250, 753, 439, 713, 439, 863, 521, 631, 500, 786, 890, 500, 500, 768, 713, 576, 987, 493,
    500, 494,
];
const DINGBATS_GLYPHS: &str = "\
    a1 a10 a100 a101 a102 a103 a104 a105 a106 a107 a108 a109 a11 a110 a111 a112 a117 a118 a119 \
    a12 a120 a121 a122 a123 a124 a125 a126 a127 a128 a129 a13 a130 a131 a132 a133 a134 a135 \
    a136 a137 a138 a139 a14 a140 a141 a142 a143 a144 a145 a146 a147 a148 a149 a15 a150 a151 \
    a152 a153 a154 a155 a156 a157 a158 a159 a16 a160 a161 a162 a163 a164 a165 a166 a167 a168 \
    a169 a17 a170 a171 a172 a173 a174 a175 a176 a177 a178 a179 a18 a180 a181 a182 a183 a184 \
    a185 a186 a187 a188 a189 a19 a190 a191 a192 a193 a194 a195 a196 a197 a198 a199 a2 a20 a200 \
    a201 a202 a203 a204 a205 a206 a21 a22 a23 a24 a25 a26 a27 a28 a29 a3 a30 a31 a32 a33 a34 \
    a35 a36 a37 a38 a39 a4 a40 a41 a42 a43 a44 a45 a46 a47 a48 a49 a5 a50 a51 a52 a53 a54 a55 \
    a56 a57 a58 a59 a6 a60 a61 a62 a63 a64 a65 a66 a67 a68 a69 a7 a70 a71 a72 a73 a74 a75 a76 \
    a77 a78 a79 a8 a81 a82 a83 a84 a85 a86 a87 a88 a89 a9 a90 a91 a92 a93 a94 a95 a96 a97 a98 \
    a99 space";
const DINGBATS_WIDTHS: [u16; 202] = [
    974, 692, 668, 732, 544, 544, 910, 911, 667, 760, 760, 626, 960, 694, 595, 776, 690, 791, 790,
    939, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 549, 788, 788, 788, 788, 788, 788, 788,
    788, 788, 788, 855, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 911, 788, 788, 788, 788,
    788, 788, 788, 788, 788, 788, 933, 894, 838, 924, 1016, 458, 924, 918, 927, 928, 928, 945, 834,
    873, 828, 924, 917, 930, 931, 463, 883, 836, 974, 867, 696, 874, 760, 946, 865, 967, 831, 873,
    927, 755, 970, 918, 748, 836, 771, 888, 748, 771, 888, 867, 961, 846, 696, 874, 974, 762, 759,
    509, 410, 762, 761, 571, 677, 763, 760, 759, 754, 786, 980, 788, 788, 790, 793, 794, 816, 823,
    789, 841, 823, 719, 833, 816, 831, 923, 744, 723, 749, 790, 792, 695, 789, 776, 768, 792, 759,
    707, 708, 682, 701, 826, 815, 494, 789, 789, 707, 687, 696, 689, 786, 787, 713, 791, 552, 785,
    791, 873, 761, 762, 759, 892, 892, 788, 784, 537, 438, 138, 277, 415, 509, 410, 234, 234, 390,
    577, 390, 276, 276, 317, 317, 334, 334, 392, 392, 668, 278,
];
pub(crate) const STANDARD_ENCODING: &str = "\
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef space \
    exclam quotedbl numbersign dollar percent ampersand quoteright parenleft parenright \
    asterisk plus comma hyphen period slash zero one two three four five six seven eight nine \
    colon semicolon less equal greater question at A B C D E F G H I J K L M N O P Q R S T U V \
    W X Y Z bracketleft backslash bracketright asciicircum underscore quoteleft a b c d e f g \
    h i j k l m n o p q r s t u v w x y z braceleft bar braceright asciitilde .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef exclamdown \
    cent sterling fraction yen florin section currency quotesingle quotedblleft guillemotleft \
    guilsinglleft guilsinglright fi fl .notdef endash dagger daggerdbl periodcentered .notdef \
    paragraph bullet quotesinglbase quotedblbase quotedblright guillemotright ellipsis \
    perthousand .notdef questiondown .notdef grave acute circumflex tilde macron breve \
    dotaccent dieresis .notdef ring cedilla .notdef hungarumlaut ogonek caron emdash .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef AE .notdef ordfeminine .notdef .notdef .notdef .notdef \
    Lslash Oslash OE ordmasculine .notdef .notdef .notdef .notdef .notdef ae .notdef .notdef \
    .notdef dotlessi .notdef .notdef lslash oslash oe germandbls .notdef .notdef .notdef \
    .notdef";
pub(crate) const WIN_ANSI_ENCODING: &str = "\
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef space \
    exclam quotedbl numbersign dollar percent ampersand quotesingle parenleft parenright \
    asterisk plus comma hyphen period slash zero one two three four five six seven eight nine \
    colon semicolon less equal greater question at A B C D E F G H I J K L M N O P Q R S T U V \
    W X Y Z bracketleft backslash bracketright asciicircum underscore grave a b c d e f g h i \
    j k l m n o p q r s t u v w x y z braceleft bar braceright asciitilde bullet Euro bullet \
    quotesinglbase florin quotedblbase ellipsis dagger daggerdbl circumflex perthousand Scaron \
    guilsinglleft OE bullet Zcaron bullet bullet quoteleft quoteright quotedblleft \
    quotedblright bullet endash emdash tilde trademark scaron guilsinglright oe bullet zcaron \
    Ydieresis space exclamdown cent sterling currency yen brokenbar section dieresis copyright \
    ordfeminine guillemotleft logicalnot hyphen registered macron degree plusminus twosuperior \
    threesuperior acute mu paragraph periodcentered cedilla onesuperior ordmasculine \
    guillemotright onequarter onehalf threequarters questiondown Agrave Aacute Acircumflex \
    Atilde Adieresis Aring AE Ccedilla Egrave Eacute Ecircumflex Edieresis Igrave Iacute \
    Icircumflex Idieresis Eth Ntilde Ograve Oacute Ocircumflex Otilde Odieresis multiply \
    Oslash Ugrave Uacute Ucircumflex Udieresis Yacute Thorn germandbls agrave aacute \
    acircumflex atilde adieresis aring ae ccedilla egrave eacute ecircumflex edieresis igrave \
    iacute icircumflex idieresis eth ntilde ograve oacute ocircumflex otilde odieresis divide \
    oslash ugrave uacute ucircumflex udieresis yacute thorn ydieresis";
pub(crate) const MAC_ROMAN_ENCODING: &str = "\
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef space \
    exclam quotedbl numbersign dollar percent ampersand quotesingle parenleft parenright \
    asterisk plus comma hyphen period slash zero one two three four five six seven eight nine \
    colon semicolon less equal greater question at A B C D E F G H I J K L M N O P Q R S T U V \
    W X Y Z bracketleft backslash bracketright asciicircum underscore grave a b c d e f g h i \
    j k l m n o p q r s t u v w x y z braceleft bar braceright asciitilde .notdef Adieresis \
    Aring Ccedilla Eacute Ntilde Odieresis Udieresis aacute agrave acircumflex adieresis \
    atilde aring ccedilla eacute egrave ecircumflex edieresis iacute igrave icircumflex \
    idieresis ntilde oacute ograve ocircumflex odieresis otilde uacute ugrave ucircumflex \
    udieresis dagger degree cent sterling section bullet paragraph germandbls registered \
    copyright trademark acute dieresis notequal AE Oslash infinity plusminus lessequal \
    greaterequal yen mu partialdiff summation product pi integral ordfeminine ordmasculine \
    Omega ae oslash questiondown exclamdown logicalnot radical florin approxequal Delta \
    guillemotleft guillemotright ellipsis space Agrave Atilde Otilde OE oe endash emdash \
    quotedblleft quotedblright quoteleft quoteright divide lozenge ydieresis Ydieresis \
    fraction currency guilsinglleft guilsinglright fi fl daggerdbl periodcentered \
    quotesinglbase quotedblbase perthousand Acircumflex Ecircumflex Aacute Edieresis Egrave \
    Iacute Icircumflex Idieresis Igrave Oacute Ocircumflex apple Ograve Uacute Ucircumflex \
    Ugrave dotlessi circumflex tilde macron breve dotaccent ring cedilla hungarumlaut ogonek \
    caron";
pub(crate) const SYMBOL_ENCODING: &str = "\
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef space \
    exclam universal numbersign existential percent ampersand suchthat parenleft parenright \
    asteriskmath plus comma minus period slash zero one two three four five six seven eight \
    nine colon semicolon less equal greater question congruent Alpha Beta Chi Delta Epsilon \
    Phi Gamma Eta Iota theta1 Kappa Lambda Mu Nu Omicron Pi Theta Rho Sigma Tau Upsilon sigma1 \
    Omega Xi Psi Zeta bracketleft therefore bracketright perpendicular underscore radicalex \
    alpha beta chi delta epsilon phi gamma eta iota phi1 kappa lambda mu nu omicron pi theta \
    rho sigma tau upsilon omega1 omega xi psi zeta braceleft bar braceright similar .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef Euro \
    Upsilon1 minute lessequal fraction infinity florin club diamond heart spade arrowboth \
    arrowleft arrowup arrowright arrowdown degree plusminus second greaterequal multiply \
    proportional partialdiff bullet divide notequal equivalence approxequal ellipsis \
    arrowvertex arrowhorizex carriagereturn aleph Ifraktur Rfraktur weierstrass circlemultiply \
    circleplus emptyset intersection union propersuperset reflexsuperset notsubset \
    propersubset reflexsubset element notelement angle gradient registerserif copyrightserif \
    trademarkserif product radical dotmath logicalnot logicaland logicalor arrowdblboth \
    arrowdblleft arrowdblup arrowdblright arrowdbldown lozenge angleleft registersans \
    copyrightsans trademarksans summation parenlefttp parenleftex parenleftbt bracketlefttp \
    bracketleftex bracketleftbt bracelefttp braceleftmid braceleftbt braceex .notdef \
    angleright integral integraltp integralex integralbt parenrighttp parenrightex \
    parenrightbt bracketrighttp bracketrightex bracketrightbt bracerighttp bracerightmid \
    bracerightbt .notdef";
pub(crate) const DINGBATS_ENCODING: &str = "\
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef space a1 \
    a2 a202 a3 a4 a5 a119 a118 a117 a11 a12 a13 a14 a15 a16 a105 a17 a18 a19 a20 a21 a22 a23 \
    a24 a25 a26 a27 a28 a6 a7 a8 a9 a10 a29 a30 a31 a32 a33 a34 a35 a36 a37 a38 a39 a40 a41 \
    a42 a43 a44 a45 a46 a47 a48 a49 a50 a51 a52 a53 a54 a55 a56 a57 a58 a59 a60 a61 a62 a63 \
    a64 a65 a66 a67 a68 a69 a70 a71 a72 a73 a74 a203 a75 a204 a76 a77 a78 a79 a81 a82 a83 a84 \
    a97 a98 a99 a100 .notdef a89 a90 a93 a94 a91 a92 a205 a85 a206 a86 a87 a88 a95 a96 .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef .notdef \
    .notdef .notdef .notdef .notdef .notdef .notdef .notdef a101 a102 a103 a104 a106 a107 a108 \
    a112 a111 a110 a109 a120 a121 a122 a123 a124 a125 a126 a127 a128 a129 a130 a131 a132 a133 \
    a134 a135 a136 a137 a138 a139 a140 a141 a142 a143 a144 a145 a146 a147 a148 a149 a150 a151 \
    a152 a153 a154 a155 a156 a157 a158 a159 a160 a161 a163 a164 a196 a165 a192 a166 a167 a168 \
    a169 a170 a171 a172 a173 a162 a174 a175 a176 a177 a178 a179 a193 a180 a199 a181 a200 a182 \
    .notdef a201 a183 a184 a197 a185 a194 a198 a186 a195 a187 a188 a189 a190 a191 .notdef";

#[cfg(test)]
mod tests {
    use super::*;

    /// The indexed lookup and the cached base widths match the AFM-order
    /// scan they replace, for every face, glyph and base encoding.
    #[test]
    fn indexed_widths_match_the_linear_glyph_scan() {
        let faces: [(&[u8], &str); 10] = [
            (b"Helvetica", LATIN_GLYPHS),
            (b"Helvetica-Bold", LATIN_GLYPHS),
            (b"Helvetica-Oblique", LATIN_GLYPHS),
            (b"Helvetica-BoldOblique", LATIN_GLYPHS),
            (b"Times-Roman", LATIN_GLYPHS),
            (b"Times-Bold", LATIN_GLYPHS),
            (b"Times-Italic", LATIN_GLYPHS),
            (b"Times-BoldItalic", LATIN_GLYPHS),
            (b"Symbol", SYMBOL_GLYPHS),
            (b"ZapfDingbats", DINGBATS_GLYPHS),
        ];
        let document = Document::new();
        for (name, glyphs) in faces {
            let face = standard_face(name).unwrap();
            let linear = |glyph: &[u8]| {
                glyphs
                    .split_ascii_whitespace()
                    .position(|candidate| candidate.as_bytes() == glyph)
                    .map(|index| f64::from(face.widths[index]))
            };
            for glyph in glyphs
                .split_ascii_whitespace()
                .chain(["", "nosuchglyph", "g123"])
            {
                assert_eq!(
                    face.width(glyph.as_bytes()),
                    linear(glyph.as_bytes()),
                    "{glyph}"
                );
            }
            for base in [
                None,
                Some(b"StandardEncoding".as_slice()),
                Some(b"WinAnsiEncoding"),
                Some(b"MacRomanEncoding"),
                Some(b"MacExpertEncoding"),
            ] {
                let table = match base {
                    None => face.builtin_encoding,
                    Some(b"StandardEncoding" | b"WinAnsiEncoding" | b"MacRomanEncoding")
                        if face.symbolic =>
                    {
                        face.builtin_encoding
                    }
                    Some(b"StandardEncoding") => STANDARD_ENCODING,
                    Some(b"WinAnsiEncoding") => WIN_ANSI_ENCODING,
                    Some(b"MacRomanEncoding") => MAC_ROMAN_ENCODING,
                    Some(_) => "",
                };
                let mut expected = table
                    .split_ascii_whitespace()
                    .map(|glyph| linear(glyph.as_bytes()))
                    .collect::<Vec<_>>();
                expected.resize(256, None);
                let differences = [Object::Integer(65), Object::Name(b"bullet".to_vec())];
                expected[65] = linear(b"bullet");
                let measured = encoded_widths(&document, &face, base, Some(&differences)).unwrap();
                assert_eq!(measured.widths, expected, "{name:?} {base:?}");
            }
        }
    }
    use lopdf::dictionary;

    fn type1(base_font: &str) -> Dictionary {
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => base_font }
    }

    #[test]
    fn helvetica_measures_proportional_glyphs_and_encoding_specific_quotes() {
        let document = Document::new();
        let mut font = type1("Helvetica");

        for (encoding, quote_width) in [("WinAnsiEncoding", 191.0), ("StandardEncoding", 222.0)] {
            font.set("Encoding", encoding);
            let widths = parse_simple_font_widths(&document, &font).unwrap();
            assert_eq!(widths.width(u16::from(b'W')).unwrap(), 944.0);
            assert_eq!(widths.width(u16::from(b'i')).unwrap(), 222.0);
            assert_eq!(widths.width(0x27).unwrap(), quote_width, "{encoding}");
        }
    }

    #[test]
    fn times_roman_mac_roman_measures_high_bytes_and_refuses_unmapped_glyphs() {
        let document = Document::new();
        let mut font = type1("Times-Roman");
        font.set("Encoding", "MacRomanEncoding");
        let widths = parse_simple_font_widths(&document, &font).unwrap();

        for (code, expected) in [(0x80, 722.0), (0x8e, 444.0), (0xa9, 760.0), (0xff, 333.0)] {
            assert_eq!(widths.width(code).unwrap(), expected, "code {code:#04x}");
        }
        for (code, glyph) in [(0xb0, "infinity"), (0xb9, "pi"), (0xf0, "apple")] {
            assert!(widths.width(code).is_err(), "{glyph} at {code:#04x}");
        }
    }

    #[test]
    fn differences_follow_ordered_code_resets_over_the_base_encoding() {
        let mut document = Document::new();
        let mut font = type1("Helvetica");
        let differences = document.add_object(vec![
            65.into(),
            Object::Name(b"i".to_vec()),
            Object::Name(b"W".to_vec()),
            Object::Name(b"i".to_vec()),
            105.into(),
            Object::Name(b"W".to_vec()),
            66.into(),
            Object::Name(b"i".to_vec()),
        ]);
        let encoding = document.add_object(dictionary! {
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => differences,
        });
        font.set("Encoding", encoding);

        let widths = parse_simple_font_widths(&document, &font).unwrap();
        for (code, expected) in [
            (0x27, 191.0),
            (65, 222.0),
            (66, 222.0),
            (67, 222.0),
            (105, 944.0),
        ] {
            assert_eq!(widths.width(code).unwrap(), expected, "code {code:#04x}");
        }
    }

    #[test]
    fn symbolic_latin_fonts_require_an_explicit_encoding() {
        let mut document = Document::new();
        let descriptor = document.add_object(dictionary! { "Flags" => 5 });
        for (face, expected) in [("Helvetica", 191.0), ("Courier", 600.0)] {
            let mut font = type1(face);
            font.set("FontDescriptor", descriptor);
            assert!(
                parse_simple_font_widths(&document, &font).is_err(),
                "{face}"
            );

            font.set("Encoding", "WinAnsiEncoding");
            let widths = parse_simple_font_widths(&document, &font).unwrap();
            assert_eq!(widths.width(0x27).unwrap(), expected, "{face}");
        }
    }

    #[test]
    fn mac_expert_encoding_measures_only_codes_overridden_by_differences() {
        let document = Document::new();
        let mut font = type1("Times-Roman");
        font.set("Encoding", dictionary! {
            "BaseEncoding" => "MacExpertEncoding",
            "Differences" => vec![65.into(), Object::Name(b"A".to_vec()), Object::Name(b"B".to_vec())],
        });
        let widths = parse_simple_font_widths(&document, &font).unwrap();
        assert_eq!(widths.width(65).unwrap(), 722.0);
        assert_eq!(widths.width(66).unwrap(), 667.0);
        assert!(widths.width(67).is_err());
    }

    #[test]
    fn null_optional_font_entries_are_omitted() {
        let mut document = Document::new();
        let null_reference = document.add_object(Object::Null);
        for null in [Object::Null, Object::Reference(null_reference)] {
            for key in ["Widths", "FontDescriptor", "Encoding"] {
                let mut font = type1("Helvetica");
                font.set(key, null.clone());
                let widths = parse_simple_font_widths(&document, &font).unwrap();
                assert_eq!(widths.width(0x27).unwrap(), 222.0, "{key} {null:?}");
            }
        }
    }

    #[test]
    fn symbolic_faces_use_builtin_encodings_and_honor_differences() {
        let document = Document::new();
        for (face, code, builtin, replacement, changed) in [
            ("Symbol", 0x41, 722.0, "Beta", 667.0),
            ("ZapfDingbats", 0x21, 974.0, "a2", 961.0),
        ] {
            let mut font = type1(face);
            let widths = parse_simple_font_widths(&document, &font).unwrap();
            assert_eq!(widths.width(code).unwrap(), builtin, "{face}");

            font.set("Encoding", "WinAnsiEncoding");
            let widths = parse_simple_font_widths(&document, &font).unwrap();
            assert_eq!(widths.width(code).unwrap(), builtin, "{face}");

            font.set("Encoding", dictionary! {
                "BaseEncoding" => "MacRomanEncoding",
                "Differences" => vec![Object::Integer(i64::from(code)), Object::Name(replacement.as_bytes().to_vec())],
            });
            let widths = parse_simple_font_widths(&document, &font).unwrap();
            assert_eq!(widths.width(code).unwrap(), changed, "{face}");
            assert_eq!(widths.width(code + 1).unwrap(), changed, "{face}");
        }
    }

    #[test]
    fn explicit_widths_take_precedence_and_missing_width_defaults_to_zero() {
        let mut document = Document::new();
        for face in ["Helvetica", "Courier"] {
            let mut font = type1(face);
            font.set("FirstChar", 87);
            font.set("LastChar", 88);
            font.set("Widths", vec![701.into(), 503.into()]);
            let widths = parse_simple_font_widths(&document, &font).unwrap();
            assert_eq!(widths.width(87).unwrap(), 701.0, "{face}");
            assert_eq!(widths.width(88).unwrap(), 503.0, "{face}");
            assert_eq!(widths.width(86).unwrap(), 0.0, "{face}");
            assert_eq!(widths.width(89).unwrap(), 0.0, "{face}");

            let program = document.add_object(lopdf::Stream::new(Dictionary::new(), Vec::new()));
            let descriptor =
                document.add_object(dictionary! { "MissingWidth" => 319, "FontFile" => program });
            font.set("FontDescriptor", descriptor);
            let widths = parse_simple_font_widths(&document, &font).unwrap();
            assert_eq!(widths.width(87).unwrap(), 701.0, "{face}");
            assert_eq!(widths.width(86).unwrap(), 319.0, "{face}");
            assert_eq!(widths.width(89).unwrap(), 319.0, "{face}");
        }
    }

    #[test]
    fn unembedded_type1_courier_preserves_fixed_advance_for_each_byte() {
        let mut document = Document::new();
        let stream = document.add_object(lopdf::Stream::new(Dictionary::new(), Vec::new()));
        for face in [
            "Courier",
            "Courier-Bold",
            "Courier-Oblique",
            "Courier-BoldOblique",
        ] {
            let mut font = type1(face);
            let widths = parse_simple_font_widths(&document, &font).unwrap();
            assert!(
                (0..=255).all(|code| widths.width(code).unwrap() == 600.0),
                "{face}"
            );

            font.set("FontDescriptor", dictionary! { "FontFile" => stream });
            assert!(
                parse_simple_font_widths(&document, &font).is_err(),
                "{face}"
            );
            font.remove(b"FontDescriptor");
            font.set("Subtype", "TrueType");
            assert!(
                parse_simple_font_widths(&document, &font).is_err(),
                "{face}"
            );
        }
    }

    #[test]
    fn malformed_explicit_widths_never_fall_back_to_standard_metrics() {
        let document = Document::new();
        let mut font = type1("Helvetica");
        font.set("FirstChar", 87);
        for malformed in [
            Object::Integer(944),
            Object::Array(Vec::new()),
            Object::Array(vec![944.into(), Object::Name(b"invalid".to_vec())]),
        ] {
            font.set("Widths", malformed.clone());
            assert!(
                parse_simple_font_widths(&document, &font).is_err(),
                "{malformed:?}"
            );
        }
    }

    #[test]
    fn refuses_unknown_fonts_and_unmeasurable_or_invalid_descriptors() {
        let mut document = Document::new();
        assert!(parse_simple_font_widths(&document, &type1("UnknownFont")).is_err());

        let mut font = type1("Helvetica");
        let stream = document.add_object(lopdf::Stream::new(Dictionary::new(), Vec::new()));
        for key in ["FontFile", "FontFile2", "FontFile3"] {
            let mut descriptor = Dictionary::new();
            descriptor.set(key, stream);
            font.set("FontDescriptor", document.add_object(descriptor));
            assert!(parse_simple_font_widths(&document, &font).is_err(), "{key}");
        }

        font.set("FontDescriptor", stream);
        assert!(parse_simple_font_widths(&document, &font).is_err());
    }

    #[test]
    fn refuses_shown_notdef_and_unknown_glyph_advances() {
        let document = Document::new();
        let mut font = type1("Helvetica");
        font.set("Encoding", dictionary! {
            "Differences" => vec![65.into(), Object::Name(b".notdef".to_vec()), Object::Name(b"UnknownGlyph".to_vec())],
        });
        let widths = parse_simple_font_widths(&document, &font).unwrap();

        for code in [0, 65, 66] {
            let error = widths.width(code).unwrap_err().to_string();
            assert!(error.contains(&format!("character code {code}")), "{error}");
        }
        assert_eq!(widths.width(87).unwrap(), 944.0);
    }
}
