//! Encode a verified TrueType program and its glyph advances as a PDF font.

use super::*;

fn compressed_stream(
    document: &mut impl PdfObjectStore,
    dictionary: Dictionary,
    bytes: Vec<u8>,
) -> ObjectId {
    let mut stream = Stream::new(dictionary, bytes);
    // Compression failure does not affect semantics or permit font substitution.
    let _ = stream.compress();
    document.add_object(stream)
}

pub(super) fn embed_font_program(
    document: &mut impl PdfObjectStore,
    program: &[u8],
    name: &str,
    glyphs: &std::collections::BTreeSet<u16>,
) -> Result<Dictionary> {
    let font = FontRef::from_index(program, 0)?;
    let metrics = font.metrics(Size::unscaled(), LocationRef::default());
    let glyph_metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
    let units = f64::from(metrics.units_per_em);
    let metric = |value: f32| number_object(f64::from(value) * 1000.0 / units);
    let remapper =
        subsetter::GlyphRemapper::new_from_glyphs(&glyphs.iter().copied().collect::<Vec<_>>());
    let subset = subsetter::subset(program, 0, &remapper)?;
    let program = compressed_stream(
        document,
        lopdf::dictionary! { "Length1" => subset.len() as i64 },
        subset,
    );
    let bounds = metrics.bounds.ok_or("Font has no global bounds")?;
    let descriptor = document.add_object(lopdf::dictionary! {
        "Type" => "FontDescriptor", "FontName" => name, "Flags" => 32,
        "FontBBox" => vec![metric(bounds.x_min), metric(bounds.y_min), metric(bounds.x_max), metric(bounds.y_max)],
        "ItalicAngle" => 0, "Ascent" => metric(metrics.ascent), "Descent" => metric(metrics.descent),
        "CapHeight" => metric(metrics.cap_height.unwrap_or(metrics.ascent)), "StemV" => 80,
        "FontFile2" => program,
    });
    // Content keeps the original glyph IDs, so both shaping evidence and the
    // ToUnicode CIDs stay independent of the subset's compact glyph numbering.
    let mapping = (0..=*glyphs.last().unwrap_or(&0))
        .flat_map(|id| remapper.get(id).unwrap_or(0).to_be_bytes())
        .collect();
    let widths: Vec<Object> = glyphs
        .iter()
        .flat_map(|&id| {
            let width = glyph_metrics.advance_width(GlyphId::new(u32::from(id)));
            [
                Object::Integer(id.into()),
                vec![metric(width.unwrap_or(0.0))].into(),
            ]
        })
        .collect();
    let mapping = compressed_stream(document, Dictionary::new(), mapping);
    let descendant = document.add_object(lopdf::dictionary! {
        "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => name,
        "CIDSystemInfo" => lopdf::dictionary! { "Registry" => Object::string_literal("Adobe"), "Ordering" => Object::string_literal("Identity"), "Supplement" => 0 },
        "FontDescriptor" => descriptor, "CIDToGIDMap" => mapping,
        "W" => widths,
    });
    let mut mapping = BTreeMap::<u16, String>::new();
    let drawn = |(_, glyph): &(u32, GlyphId)| glyphs.contains(&(glyph.to_u32() as u16));
    for (codepoint, glyph) in font.charmap().mappings().filter(drawn) {
        if let Some(character) = char::from_u32(codepoint) {
            // Presentation forms and ligatures extract as their logical
            // sequence even in readers that do not consume ActualText.
            let text = if matches!(codepoint, 0xfb00..=0xfdff | 0xfe70..=0xfeff) {
                character.to_string().nfkc().collect()
            } else {
                character.to_string()
            };
            mapping.entry(glyph.to_u32() as u16).or_insert(text);
        }
    }
    let mut cmap = String::from("/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /EVBAnnotationSans def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n");
    let entries: Vec<_> = mapping.into_iter().collect();
    for chunk in entries.chunks(100) {
        cmap.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (glyph, text) in chunk {
            cmap.push_str(&format!("<{glyph:04X}> <{}>\n", unicode_hex(text, false)));
        }
        cmap.push_str("endbfchar\n");
    }
    cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend");
    let to_unicode = compressed_stream(document, Dictionary::new(), cmap.into_bytes());
    Ok(lopdf::dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => name,
        "Encoding" => "Identity-H", "DescendantFonts" => vec![Object::Reference(descendant)],
        "ToUnicode" => to_unicode,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimpleFontEncoding {
    Ascii,
    WinAnsi,
}

impl SimpleFontEncoding {
    pub(crate) fn encode_char(self, c: char) -> Option<u8> {
        if c.is_control() {
            return None;
        }
        match self {
            Self::Ascii => (c.is_ascii() && !c.is_ascii_control()).then_some(c as u8),
            Self::WinAnsi => {
                let encoding = lopdf::Encoding::SimpleEncoding(b"WinAnsiEncoding");
                let mut utf8 = [0u8; 4];
                let scalar: &str = c.encode_utf8(&mut utf8);
                let bytes = encoding.string_to_bytes(scalar);
                if bytes.len() != 1 {
                    return None;
                }
                // ISO 32000-1 Annex D.2 Note 3 assigns 0x95 to bullet; lopdf's
                // linear scan matches the unused 0x7F bullet alias first.
                let code = if c == '\u{2022}' && bytes[0] == 0x7F {
                    0x95
                } else {
                    bytes[0]
                };
                if code < 0x20 {
                    return None;
                }
                let decoded = encoding.bytes_to_string(&[code]).ok()?;
                (decoded == scalar).then_some(code)
            }
        }
    }

    pub(crate) fn encode_str(self, text: &str) -> Option<Vec<u8>> {
        text.chars().map(|c| self.encode_char(c)).collect()
    }
}

pub(crate) struct SimpleFont {
    pub(crate) encoding: SimpleFontEncoding,
    pub(crate) advances: [f64; 256],
}

/// Rounded advance widths (in 1/1000 em) for WinAnsi byte codes 0x00..=0xFF
/// from the pinned Liberation Sans metric-compatible Helvetica faces.
/// `UNMAPPED_ADVANCE` marks control/undefined WinAnsi codes.
/// Verified against all four TTFs in `tests/fixtures/fonts/liberation-sans/` by tests.
const UNMAPPED_ADVANCE: u16 = u16::MAX;

#[rustfmt::skip]
const HELVETICA_REGULAR_ADVANCES: [u16; 256] = [
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, UNMAPPED_ADVANCE,
    556, UNMAPPED_ADVANCE, 222, 556, 333, 1000, 556, 556, 333, 1000, 667, 333, 1000, UNMAPPED_ADVANCE, 611, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, 222, 222, 333, 333, 350, 556, 1000, 333, 1000, 500, 333, 944, UNMAPPED_ADVANCE, 500, 667,
    UNMAPPED_ADVANCE, 333, 556, 556, 556, 556, 260, 556, 333, 737, 370, 556, 584, UNMAPPED_ADVANCE, 737, 552,
    400, 549, 333, 333, 333, 576, 537, 278, 333, 333, 365, 556, 834, 834, 834, 611,
    667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278,
    722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611,
    556, 556, 556, 556, 556, 556, 889, 500, 556, 556, 556, 556, 278, 278, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 549, 611, 556, 556, 556, 556, 500, 556, 500,
];

#[rustfmt::skip]
const HELVETICA_BOLD_ADVANCES: [u16; 256] = [
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE, UNMAPPED_ADVANCE,
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611,
    975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556,
    333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611,
    611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584, UNMAPPED_ADVANCE,
    556, UNMAPPED_ADVANCE, 278, 556, 500, 1000, 556, 556, 333, 1000, 667, 333, 1000, UNMAPPED_ADVANCE, 611, UNMAPPED_ADVANCE,
    UNMAPPED_ADVANCE, 278, 278, 500, 500, 350, 556, 1000, 333, 1000, 556, 333, 944, UNMAPPED_ADVANCE, 500, 667,
    UNMAPPED_ADVANCE, 333, 556, 556, 556, 556, 280, 556, 333, 737, 370, 556, 584, UNMAPPED_ADVANCE, 737, 552,
    400, 549, 333, 333, 333, 576, 556, 278, 333, 333, 365, 556, 834, 834, 834, 611,
    722, 722, 722, 722, 722, 722, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278,
    722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611,
    556, 556, 556, 556, 556, 556, 889, 556, 556, 556, 556, 556, 278, 278, 278, 278,
    611, 611, 611, 611, 611, 611, 611, 549, 611, 611, 611, 611, 611, 556, 611, 556,
];

fn helvetica_substitute_advances(base: &[u8]) -> Option<&'static [u16; 256]> {
    match base {
        b"Helvetica" | b"Helvetica-Oblique" => Some(&HELVETICA_REGULAR_ADVANCES),
        b"Helvetica-Bold" | b"Helvetica-BoldOblique" => Some(&HELVETICA_BOLD_ADVANCES),
        _ => None,
    }
}

/// Retain a simple source font only when every painted character encodes cleanly
/// into one byte and its advance can be measured. Otherwise both wrapping and
/// painting use the portable Unicode font.
pub(crate) fn simple_font_metrics(
    document: &Document,
    font: &Object,
    text: &str,
) -> Option<SimpleFont> {
    let dictionary = document.dereference(font).ok()?.1.as_dict().ok()?;
    if !matches!(
        dictionary.get(b"Subtype").and_then(Object::as_name).ok(),
        Some(b"Type1" | b"TrueType")
    ) {
        return None;
    }
    let encoding_name = match dictionary.get(b"Encoding").ok() {
        None => Some(b"StandardEncoding".as_slice()),
        Some(value) => match document.dereference(value).ok()?.1 {
            Object::Null => Some(b"StandardEncoding".as_slice()),
            Object::Name(name) => Some(name.as_slice()),
            _ => None,
        },
    };
    let simple_encoding = match encoding_name {
        Some(b"WinAnsiEncoding") => SimpleFontEncoding::WinAnsi,
        Some(b"StandardEncoding" | b"MacRomanEncoding") => SimpleFontEncoding::Ascii,
        _ => return None,
    };
    let base = dictionary
        .get(b"BaseFont")
        .and_then(Object::as_name)
        .ok()
        .unwrap_or_default();
    let substitute_advances = helvetica_substitute_advances(base);
    let widths = dictionary
        .get(b"Widths")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_array().ok());
    let first = dictionary
        .get(b"FirstChar")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_i64().ok())
        .unwrap_or(0);
    let last = dictionary
        .get(b"LastChar")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_i64().ok());
    let missing = dictionary
        .get(b"FontDescriptor")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_dict().ok())
        .and_then(|d| {
            object_to_f64(document.dereference(d.get(b"MissingWidth").ok()?).ok()?.1).ok()
        });
    let mut advances = [0.0; 256];
    for c in text.chars().filter(|c| !matches!(c, '\n' | '\r')) {
        let code = simple_encoding.encode_char(c)?;
        let value = if let Some(widths) = widths {
            let code_i64 = i64::from(code);
            let in_range = last.is_none_or(|last_char| code_i64 <= last_char);
            in_range
                .then(|| {
                    code_i64
                        .checked_sub(first)
                        .and_then(|i| usize::try_from(i).ok())
                })
                .flatten()
                .and_then(|i| widths.get(i))
                .and_then(|v| object_to_f64(document.dereference(v).ok()?.1).ok())
                .or(missing)?
        } else if crate::text_layer::COURIER_FONTS.contains(&base) {
            600.0
        } else {
            let table = substitute_advances?;
            let advance = table[usize::from(code)];
            if advance == UNMAPPED_ADVANCE {
                return None;
            }
            f64::from(advance)
        };
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        advances[usize::from(code)] = if widths.is_none() {
            value.round()
        } else {
            value
        };
    }
    Some(SimpleFont {
        encoding: simple_encoding,
        advances,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helvetica_advance_tables_match_pinned_liberation_sans_ttfs() {
        let faces: [(&[u8], &[u8]); 4] = [
            (
                b"Helvetica",
                include_bytes!(
                    "../../../tests/fixtures/fonts/liberation-sans/LiberationSans-Regular.ttf"
                ),
            ),
            (
                b"Helvetica-Bold",
                include_bytes!(
                    "../../../tests/fixtures/fonts/liberation-sans/LiberationSans-Bold.ttf"
                ),
            ),
            (
                b"Helvetica-Oblique",
                include_bytes!(
                    "../../../tests/fixtures/fonts/liberation-sans/LiberationSans-Italic.ttf"
                ),
            ),
            (
                b"Helvetica-BoldOblique",
                include_bytes!(
                    "../../../tests/fixtures/fonts/liberation-sans/LiberationSans-BoldItalic.ttf"
                ),
            ),
        ];
        let win_ansi = lopdf::Encoding::SimpleEncoding(b"WinAnsiEncoding");

        for (base_name, bytes) in faces {
            let table = helvetica_substitute_advances(base_name)
                .expect("Helvetica face must resolve to a table");
            let face =
                FontRef::from_index(bytes, 0).expect("pinned Liberation Sans TTF must parse");
            let metrics = face.metrics(Size::unscaled(), LocationRef::default());
            let glyph_metrics = face.glyph_metrics(Size::unscaled(), LocationRef::default());
            let charmap = face.charmap();

            for code in 0u8..=255u8 {
                let decoded = (code >= 0x20)
                    .then(|| win_ansi.bytes_to_string(&[code]).ok())
                    .flatten()
                    .and_then(|s| {
                        let mut chars = s.chars();
                        let ch = chars.next()?;
                        (chars.next().is_none()
                            && SimpleFontEncoding::WinAnsi.encode_char(ch) == Some(code))
                        .then_some(ch)
                    });
                let expected = decoded
                    .and_then(|ch| charmap.map(ch))
                    .and_then(|gid| glyph_metrics.advance_width(gid))
                    .map(|w| {
                        (f64::from(w) * 1000.0 / f64::from(metrics.units_per_em)).round() as u16
                    })
                    .unwrap_or(UNMAPPED_ADVANCE);
                assert_eq!(
                    table[usize::from(code)],
                    expected,
                    "mismatch for {} code 0x{code:02X} ({decoded:?})",
                    String::from_utf8_lossy(base_name),
                );
            }
        }
    }
}
