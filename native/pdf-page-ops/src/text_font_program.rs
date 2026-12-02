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
    let program: Option<&[u8]> = match base {
        b"Helvetica" => Some(include_bytes!(
            "../../../public/pdf/standard_fonts/LiberationSans-Regular.ttf"
        )),
        b"Helvetica-Bold" => Some(include_bytes!(
            "../../../public/pdf/standard_fonts/LiberationSans-Bold.ttf"
        )),
        b"Helvetica-Oblique" => Some(include_bytes!(
            "../../../public/pdf/standard_fonts/LiberationSans-Italic.ttf"
        )),
        b"Helvetica-BoldOblique" => Some(include_bytes!(
            "../../../public/pdf/standard_fonts/LiberationSans-BoldItalic.ttf"
        )),
        _ => None,
    };
    let substitute_face = program.and_then(|bytes| FontRef::from_index(bytes, 0).ok());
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
            let face = substitute_face.as_ref()?;
            f64::from(
                face.glyph_metrics(Size::unscaled(), LocationRef::default())
                    .advance_width(face.charmap().map(c)?)?,
            ) * 1000.0
                / f64::from(
                    face.metrics(Size::unscaled(), LocationRef::default())
                        .units_per_em,
                )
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
