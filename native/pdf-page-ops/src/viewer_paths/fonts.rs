//! A font's PDF widths position the next glyph. The font program supplies only
//! the outline, in its native units. Do not substitute Unicode from /ToUnicode
//! for glyph selection, including on pages with /ActualText.
use super::*;
use crate::text_layer::{
    DINGBATS_ENCODING, MAC_ROMAN_ENCODING, STANDARD_ENCODING, SYMBOL_ENCODING, WIN_ANSI_ENCODING,
};
use crate::{ByteSource, FontMetrics, PdfObjectSource, SourcePdf};
use hayro_font::StandardFont;
use lopdf::{Dictionary, Document};
use skrifa::{
    font::{Blob, Format, Kind},
    raw::{ps::agl, TableProvider},
    DrawMemory, Font, GlyphId, GlyphSource, GlyphSourceOrder, OutlineSource, PathSink, ScalerFont,
};
use std::collections::HashMap;

const MAX_FONT_BYTES: usize = 8 * 1024 * 1024;
const MAX_FONTS: usize = 64;
const MAX_CID_MAP_BYTES: usize = 2 * 65_536;
const MAX_DIFFERENCES_LEN: usize = 512;

pub(super) struct Fonts<'a> {
    selected: Vec<FontEntry<'a>>,
    bytes_left: usize,
    definitions: usize,
    draw_scratch: Vec<u8>,
}

struct FontEntry<'a> {
    object: &'a Object,
    metrics: FontMetrics,
    program: Option<Program>,
}

struct Program {
    scaler: ScalerFont,
    units: f64,
    num_glyphs: u32,
    encoding: GlyphMap,
    outlines: HashMap<u16, Option<usize>>,
}

enum GlyphMap {
    Identity,
    CffCid,
    Cid(Vec<u8>),
    Simple(Box<[u16; 256]>),
}

impl GlyphMap {
    fn glyph(&self, font: &Font, num_glyphs: u32, code: u16) -> Option<u16> {
        let id = match self {
            Self::Identity => code,
            Self::CffCid => u16::try_from(font.glyph_by_cid(u32::from(code))?.to_u32()).ok()?,
            Self::Cid(bytes) => {
                let i = usize::from(code) * 2;
                u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?])
            }
            Self::Simple(map) => *map.get(usize::from(code))?,
        };
        (id != 0 && u32::from(id) < num_glyphs).then_some(id)
    }
}

impl<'a> Fonts<'a> {
    pub(super) fn new() -> Self {
        Self {
            selected: Vec::new(),
            bytes_left: 24 * 1024 * 1024,
            definitions: 0,
            draw_scratch: Vec::new(),
        }
    }

    pub(super) fn select(
        &mut self,
        doc: &'a Document,
        object: &'a Object,
    ) -> Result<usize, &'static str> {
        let object = doc.resolved(object).map_err(|_| "unresolved font")?;
        // Identity is the resolved dictionary, not the resource name. A Form
        // may bind the same name to an entirely different font.
        if let Some(index) = self
            .selected
            .iter()
            .position(|font| std::ptr::eq(font.object, object))
        {
            return Ok(index);
        }
        if self.selected.len() == MAX_FONTS {
            return Err("too many fonts");
        }
        let dict = object.as_dict().map_err(|_| "invalid font")?;
        match name(doc, dict, b"Subtype") {
            Some(b"Type0") => {
                let descendant = descendant(doc, dict).ok_or("invalid descendant font")?;
                match optional_entry(doc, descendant, b"W") {
                    Ok(None) => {}
                    Ok(Some(raw)) if matches!(doc.resolved(raw), Ok(Object::Array(_))) => {}
                    _ => return Err("invalid CID widths"),
                }
                match optional_entry(doc, descendant, b"DW") {
                    Ok(None) => {}
                    Ok(Some(raw))
                        if matches!(
                            doc.resolved(raw),
                            Ok(Object::Real(_) | Object::Integer(_))
                        ) => {}
                    _ => return Err("invalid CID default width"),
                }
            }
            Some(b"Type1" | b"TrueType") => match optional_entry(doc, dict, b"Widths") {
                Ok(None) => {}
                Ok(Some(raw)) if matches!(doc.resolved(raw), Ok(Object::Array(v)) if v.len() <= 256) =>
                    {}
                _ => return Err("invalid simple font widths"),
            },
            _ => return Err("unsupported font"),
        }
        let metrics =
            crate::parse_font_metrics(doc, object).map_err(|_| "unsupported font metrics")?;
        let index = self.selected.len();
        self.selected.push(FontEntry {
            object,
            metrics,
            program: None,
        });
        Ok(index)
    }

    pub(super) fn metrics(&self, index: usize) -> &FontMetrics {
        &self.selected[index].metrics
    }

    /// Allocate a display-list definition once per visible glyph. Spaces and
    /// other empty outlines advance the text matrix without emitting a draw.
    pub(super) fn outline<S: ByteSource>(
        &mut self,
        pdf: &SourcePdf<S>,
        compiler: &mut Compiler,
        index: usize,
        code: u16,
    ) -> Result<Option<(usize, f64)>, &'static str> {
        let font = &mut self.selected[index];
        let program = match &mut font.program {
            Some(program) => program,
            slot => {
                let dict = font.object.as_dict().map_err(|_| "invalid font")?;
                slot.insert(
                    Program::load(pdf, dict, &mut self.bytes_left)
                        .ok_or("unsupported font program")?,
                )
            }
        };
        let gid = program
            .encoding
            .glyph(program.scaler.font(), program.num_glyphs, code)
            .ok_or("missing glyph")?;
        if let Some(entry) = program.outlines.get(&gid) {
            return Ok(entry.map(|i| (i, program.units)));
        }
        let path = program
            .path(gid, &mut self.draw_scratch)
            .ok_or("invalid outline")?;
        compiler.path.charge_ops(path.ops.len())?;
        let entry = if path.ops.is_empty() {
            None
        } else {
            compiler.emit(DrawCommand::DefineGlyph { path })?;
            self.definitions += 1;
            Some(self.definitions - 1)
        };
        program.outlines.insert(gid, entry);
        Ok(entry.map(|i| (i, program.units)))
    }
}

fn name<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    dict.get_deref(key, doc).ok()?.as_name().ok()
}

fn optional_entry<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> Result<Option<&'a Object>, ()> {
    match dict.get(key) {
        Err(_) => Ok(None),
        Ok(raw) => match doc.resolved(raw) {
            Ok(Object::Null) => Ok(None),
            Ok(_) => Ok(Some(raw)),
            Err(_) => Err(()),
        },
    }
}

fn optional_descriptor<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
) -> Result<Option<&'a Dictionary>, ()> {
    match optional_entry(doc, dict, b"FontDescriptor")? {
        None => Ok(None),
        Some(raw) => doc
            .resolved(raw)
            .ok()
            .and_then(|obj| obj.as_dict().ok())
            .map(Some)
            .ok_or(()),
    }
}

fn descendant<'a>(doc: &'a Document, font: &'a Dictionary) -> Option<&'a Dictionary> {
    let [object] = font
        .get_deref(b"DescendantFonts", doc)
        .ok()?
        .as_array()
        .ok()?
        .as_slice()
    else {
        return None;
    };
    doc.resolved(object).ok()?.as_dict().ok()
}

fn stream_bytes<S: ByteSource>(
    pdf: &SourcePdf<S>,
    object: &Object,
    limit: usize,
    left: &mut usize,
) -> Option<Vec<u8>> {
    let (id, stream) = pdf.document.dereference(object).ok()?;
    let limit = limit.min(*left);
    let stream = pdf.with_bytes(id?, stream.as_stream().ok()?, limit).ok()?;
    if stream.content.len() > limit {
        return None;
    }
    let decoded = crate::decode_stream_strict(&pdf.document, &stream, limit)?;
    *left = left.checked_sub(decoded.len())?;
    Some(decoded)
}

#[derive(Clone, Copy)]
enum EmbeddedKind {
    Type1,
    TrueType,
    Type1C,
    CidFontType0C,
    OpenType,
}

fn embedded_stream<'a>(
    doc: &'a Document,
    descriptor: &'a Dictionary,
) -> Option<Option<(EmbeddedKind, &'a Object)>> {
    let f1 = optional_entry(doc, descriptor, b"FontFile").ok()?;
    let f2 = optional_entry(doc, descriptor, b"FontFile2").ok()?;
    let f3 = optional_entry(doc, descriptor, b"FontFile3").ok()?;
    match (f1, f2, f3) {
        (None, None, None) => Some(None),
        (Some(raw), None, None) => {
            doc.resolved(raw).ok()?.as_stream().ok()?;
            Some(Some((EmbeddedKind::Type1, raw)))
        }
        (None, Some(raw), None) => {
            doc.resolved(raw).ok()?.as_stream().ok()?;
            Some(Some((EmbeddedKind::TrueType, raw)))
        }
        (None, None, Some(raw)) => {
            let stream = doc.resolved(raw).ok()?.as_stream().ok()?;
            let kind = match name(doc, &stream.dict, b"Subtype")? {
                b"Type1C" => EmbeddedKind::Type1C,
                b"CIDFontType0C" => EmbeddedKind::CidFontType0C,
                b"OpenType" => EmbeddedKind::OpenType,
                _ => return None,
            };
            Some(Some((kind, raw)))
        }
        _ => None,
    }
}

/// Share the same Standard 14 outlines as the tile rasterizer. The PDF
/// metrics still own advances, including any document-specific /Widths.
fn standard_font(base: &[u8]) -> Option<StandardFont> {
    use StandardFont::*;
    [
        Helvetica,
        HelveticaBold,
        HelveticaOblique,
        HelveticaBoldOblique,
        TimesRoman,
        TimesBold,
        TimesItalic,
        TimesBoldItalic,
        Courier,
        CourierBold,
        CourierOblique,
        CourierBoldOblique,
        Symbol,
        ZapfDingBats,
    ]
    .into_iter()
    .find(|face| face.postscript_name().as_bytes() == base)
}

fn validate_sfnt_tables(font: &Font) -> Option<()> {
    let tables = font.tables();
    if tables.colr_data().is_some()
        || tables.cbdt_data().is_some()
        || tables.sbix_data().is_some()
        || tables.svg_data().is_some()
        || tables.fvar_data().is_some()
        || tables.varc_data().is_some()
    {
        return None;
    }
    if let Ok(post) = tables.post() {
        if !matches!(
            post.version().to_major_minor(),
            (1, 0) | (2, 0) | (2, 5) | (3, 0)
        ) {
            return None;
        }
    }
    Some(())
}

fn load_scaler(
    blob: Blob,
    expected_format: Format,
    expected_source: OutlineSource,
) -> Option<(ScalerFont, f64, u32)> {
    if Format::new(blob.as_ref()) != Some(expected_format) {
        return None;
    }
    let font = Font::new(blob, 0)?;
    if matches!(font.kind(), Kind::Sfnt(..)) {
        validate_sfnt_tables(&font)?;
    }
    let metrics = *font.metrics();
    if !(16..=16384).contains(&metrics.raw_units_per_em) || metrics.num_glyphs == 0 {
        return None;
    }
    let order = match expected_source {
        OutlineSource::Glyf => GlyphSourceOrder::new(&[GlyphSource::Glyf]),
        OutlineSource::Cff => GlyphSourceOrder::new(&[GlyphSource::Cff]),
        OutlineSource::Type1 => GlyphSourceOrder::new(&[GlyphSource::Type1]),
        _ => return None,
    };
    let scaler = ScalerFont::unhinted(skrifa::ScalerSource::new(font, order), None);
    if scaler.outline_source() != Some(expected_source) {
        return None;
    }
    Some((
        scaler,
        f64::from(metrics.raw_units_per_em),
        metrics.num_glyphs,
    ))
}

impl Program {
    fn load<S: ByteSource>(
        pdf: &SourcePdf<S>,
        font: &Dictionary,
        left: &mut usize,
    ) -> Option<Self> {
        let doc = &pdf.document;
        let subtype = name(doc, font, b"Subtype")?;
        let (scaler, units, num_glyphs, encoding) = match subtype {
            b"Type0" => Self::load_type0(pdf, font, left)?,
            b"Type1" => Self::load_type1(pdf, font, left)?,
            b"TrueType" => Self::load_truetype(pdf, font, left)?,
            _ => return None,
        };
        Some(Self {
            scaler,
            units,
            num_glyphs,
            encoding,
            outlines: HashMap::new(),
        })
    }

    fn load_type0<S: ByteSource>(
        pdf: &SourcePdf<S>,
        font: &Dictionary,
        left: &mut usize,
    ) -> Option<(ScalerFont, f64, u32, GlyphMap)> {
        let doc = &pdf.document;
        let child = descendant(doc, font)?;
        let cid_subtype = name(doc, child, b"Subtype")?;
        let descriptor = optional_descriptor(doc, child).ok()??;
        let (kind, raw_stream) = embedded_stream(doc, descriptor)??;
        match (cid_subtype, kind) {
            (b"CIDFontType2", EmbeddedKind::TrueType | EmbeddedKind::OpenType) => {
                let bytes = stream_bytes(pdf, raw_stream, MAX_FONT_BYTES, left)?;
                let (scaler, units, num_glyphs) =
                    load_scaler(Blob::from(bytes), Format::Sfnt(1), OutlineSource::Glyf)?;
                let encoding = match optional_entry(doc, child, b"CIDToGIDMap").ok()? {
                    None => GlyphMap::Identity,
                    Some(raw) => match doc.resolved(raw).ok()? {
                        Object::Name(n) if n == b"Identity" => GlyphMap::Identity,
                        Object::Stream(_) => {
                            let map = stream_bytes(pdf, raw, MAX_CID_MAP_BYTES, left)?;
                            if !map.len().is_multiple_of(2) {
                                return None;
                            }
                            GlyphMap::Cid(map)
                        }
                        _ => return None,
                    },
                };
                Some((scaler, units, num_glyphs, encoding))
            }
            (b"CIDFontType0", EmbeddedKind::CidFontType0C) => {
                validate_identity_cid_map(doc, child)?;
                let bytes = stream_bytes(pdf, raw_stream, MAX_FONT_BYTES, left)?;
                let (scaler, units, num_glyphs) =
                    load_scaler(Blob::from(bytes), Format::Cff(1), OutlineSource::Cff)?;
                let encoding = if scaler.font().is_cid_keyed() {
                    GlyphMap::CffCid
                } else {
                    GlyphMap::Identity
                };
                Some((scaler, units, num_glyphs, encoding))
            }
            (b"CIDFontType0", EmbeddedKind::OpenType) => {
                validate_identity_cid_map(doc, child)?;
                let bytes = stream_bytes(pdf, raw_stream, MAX_FONT_BYTES, left)?;
                let (scaler, units, num_glyphs) =
                    load_scaler(Blob::from(bytes), Format::Sfnt(1), OutlineSource::Cff)?;
                let cff = scaler
                    .font()
                    .outline_glyphs_with(GlyphSourceOrder::new(&[GlyphSource::Cff]))
                    .cff_font()?;
                let encoding = if cff.is_cid() {
                    // Reject ambiguous CID-keyed OpenType CFF whose charset
                    // diverges from GID order unless CID == GID everywhere.
                    let charset = cff.charset()?;
                    let mut count = 0u32;
                    for (gid, cid) in charset.iter() {
                        if gid.to_u32() != count || u32::from(cid.to_u16()) != count {
                            return None;
                        }
                        count += 1;
                    }
                    if count != num_glyphs {
                        return None;
                    }
                    GlyphMap::Identity
                } else {
                    GlyphMap::Identity
                };
                Some((scaler, units, num_glyphs, encoding))
            }
            _ => None,
        }
    }

    fn load_type1<S: ByteSource>(
        pdf: &SourcePdf<S>,
        font: &Dictionary,
        left: &mut usize,
    ) -> Option<(ScalerFont, f64, u32, GlyphMap)> {
        let doc = &pdf.document;
        let descriptor = optional_descriptor(doc, font).ok()?;
        let embedded = match descriptor {
            Some(desc) => embedded_stream(doc, desc)?,
            None => None,
        };
        let Some((kind, raw_stream)) = embedded else {
            let std = standard_font(name(doc, font, b"BaseFont")?)?;
            let symbolic = match std {
                StandardFont::Symbol => Some(SYMBOL_ENCODING),
                StandardFont::ZapfDingBats => Some(DINGBATS_ENCODING),
                _ => None,
            };
            if symbolic.is_none()
                && optional_entry(doc, font, b"Encoding").ok()?.is_none()
                && descriptor.is_some_and(|desc| {
                    optional_entry(doc, desc, b"Flags")
                        .ok()
                        .flatten()
                        .and_then(|raw| doc.resolved(raw).ok())
                        .and_then(|obj| obj.as_i64().ok())
                        .is_some_and(|flags| flags & 4 != 0)
                })
            {
                return None;
            }
            let (bytes, _) = std.get_font_data();
            let (scaler, units, num_glyphs) =
                load_scaler(Blob::Shared(bytes), Format::Cff(1), OutlineSource::Cff)?;
            let encoding = simple_ps_map(
                doc,
                font,
                scaler.font(),
                PsBasePolicy::Standard { symbolic },
            )?;
            return Some((scaler, units, num_glyphs, encoding));
        };
        let (scaler, units, num_glyphs) = match kind {
            EmbeddedKind::Type1 => {
                let bytes = stream_bytes(pdf, raw_stream, MAX_FONT_BYTES, left)?;
                let bytes = normalize_type1_font_file(doc, raw_stream, bytes)?;
                let loaded = load_scaler(Blob::from(bytes), Format::Type1, OutlineSource::Type1)?;
                if loaded.0.font().is_cid_keyed() || !loaded.0.font().axes().is_empty() {
                    return None;
                }
                loaded
            }
            EmbeddedKind::Type1C => {
                let bytes = stream_bytes(pdf, raw_stream, MAX_FONT_BYTES, left)?;
                let loaded = load_scaler(Blob::from(bytes), Format::Cff(1), OutlineSource::Cff)?;
                if loaded.0.font().is_cid_keyed() {
                    return None;
                }
                loaded
            }
            EmbeddedKind::OpenType => {
                let bytes = stream_bytes(pdf, raw_stream, MAX_FONT_BYTES, left)?;
                let loaded = load_scaler(Blob::from(bytes), Format::Sfnt(1), OutlineSource::Cff)?;
                let cff = loaded
                    .0
                    .font()
                    .outline_glyphs_with(GlyphSourceOrder::new(&[GlyphSource::Cff]))
                    .cff_font()?;
                if cff.is_cid() {
                    return None;
                }
                loaded
            }
            _ => return None,
        };
        let encoding = simple_ps_map(doc, font, scaler.font(), PsBasePolicy::Embedded)?;
        Some((scaler, units, num_glyphs, encoding))
    }

    fn load_truetype<S: ByteSource>(
        pdf: &SourcePdf<S>,
        font: &Dictionary,
        left: &mut usize,
    ) -> Option<(ScalerFont, f64, u32, GlyphMap)> {
        let doc = &pdf.document;
        let descriptor = optional_descriptor(doc, font).ok()??;
        if descriptor.get_deref(b"Flags", doc).ok()?.as_i64().ok()? & 4 != 0 {
            return None;
        }
        let (kind, raw_stream) = embedded_stream(doc, descriptor)??;
        let bytes = stream_bytes(pdf, raw_stream, MAX_FONT_BYTES, left)?;
        let (scaler, units, num_glyphs) = match kind {
            EmbeddedKind::TrueType => {
                load_scaler(Blob::from(bytes), Format::Sfnt(1), OutlineSource::Glyf)?
            }
            EmbeddedKind::OpenType => {
                let blob = Blob::from(bytes);
                if let Some(loaded) =
                    load_scaler(blob.clone(), Format::Sfnt(1), OutlineSource::Glyf)
                {
                    loaded
                } else {
                    let loaded = load_scaler(blob, Format::Sfnt(1), OutlineSource::Cff)?;
                    let cff = loaded
                        .0
                        .font()
                        .outline_glyphs_with(GlyphSourceOrder::new(&[GlyphSource::Cff]))
                        .cff_font()?;
                    if cff.is_cid() {
                        return None;
                    }
                    loaded
                }
            }
            _ => return None,
        };
        let encoding = simple_truetype_map(doc, font, scaler.font())?;
        Some((scaler, units, num_glyphs, encoding))
    }

    fn path(&self, id: u16, scratch: &mut Vec<u8>) -> Option<PathData> {
        let outline = self.scaler.outline(GlyphId::new(u32::from(id)))?;
        let mut pen = Pen::default();
        let needed = outline.required_memory_size();
        if scratch.len() < needed {
            scratch.resize(needed, 0);
        }
        outline
            .draw(DrawMemory::Buffer(&mut scratch[..needed]), &mut pen)
            .ok()?;
        (!pen.invalid).then_some(pen.path)
    }
}

/// Wrap a raw PDF `/FontFile` clear-text + binary `eexec` stream into PFB using
/// `/Length1` and `/Length2` so `read-fonts` decrypts the exact binary segment
/// even if its first bytes happen to be ASCII whitespace or hex digits.
fn normalize_type1_font_file(
    doc: &Document,
    raw_stream: &Object,
    bytes: Vec<u8>,
) -> Option<Vec<u8>> {
    if bytes.starts_with(&[0x80, 0x01]) {
        return Some(bytes);
    }
    let stream = doc.resolved(raw_stream).ok()?.as_stream().ok()?;
    let len1 = optional_entry(doc, &stream.dict, b"Length1")
        .ok()?
        .and_then(|v| doc.resolved(v).ok())
        .and_then(|v| v.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v > 0);
    let len2 = optional_entry(doc, &stream.dict, b"Length2")
        .ok()?
        .and_then(|v| doc.resolved(v).ok())
        .and_then(|v| v.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v > 0);
    let (Some(len1), Some(len2)) = (len1, len2) else {
        return Some(bytes);
    };
    let Some(end2) = len1.checked_add(len2).filter(|&end| end <= bytes.len()) else {
        return Some(bytes);
    };
    let header = &bytes[..len1];
    let encrypted = &bytes[len1..end2];
    let trimmed = header.trim_ascii_end();
    // Require `eexec` followed by at least one whitespace delimiter inside
    // `Length1` (ISO 32000-1 §9.9 Table 127) and binary (non-ASCII-hex) data
    // in `Length2`.
    let ends_with_eexec = trimmed.len() < header.len()
        && trimmed.ends_with(b"eexec")
        && trimmed
            .len()
            .checked_sub(b"eexec".len() + 1)
            .is_none_or(|idx| trimmed[idx].is_ascii_whitespace());
    let is_binary = !encrypted
        .iter()
        .all(|b| b.is_ascii_hexdigit() || b.is_ascii_whitespace());
    if !ends_with_eexec || !is_binary {
        return Some(bytes);
    }
    let header_len = u32::try_from(header.len()).ok()?;
    let encrypted_len = u32::try_from(encrypted.len()).ok()?;
    let mut pfb = Vec::with_capacity(6 + header.len() + 6 + encrypted.len() + 2);
    pfb.extend_from_slice(&[0x80, 0x01]);
    pfb.extend_from_slice(&header_len.to_le_bytes());
    pfb.extend_from_slice(header);
    pfb.extend_from_slice(&[0x80, 0x02]);
    pfb.extend_from_slice(&encrypted_len.to_le_bytes());
    pfb.extend_from_slice(encrypted);
    pfb.extend_from_slice(&[0x80, 0x03]);
    Some(pfb)
}

fn validate_identity_cid_map(doc: &Document, child: &Dictionary) -> Option<()> {
    match optional_entry(doc, child, b"CIDToGIDMap").ok()? {
        None => Some(()),
        Some(raw) => match doc.resolved(raw).ok()? {
            Object::Name(n) if n == b"Identity" => Some(()),
            _ => None,
        },
    }
}

fn named_encoding_table(name: &[u8]) -> Option<&'static str> {
    Some(match name {
        b"StandardEncoding" => STANDARD_ENCODING,
        b"WinAnsiEncoding" => WIN_ANSI_ENCODING,
        b"MacRomanEncoding" => MAC_ROMAN_ENCODING,
        _ => return None,
    })
}

struct ParsedEncoding<'a> {
    base: Option<&'a [u8]>,
    differences: Option<&'a [Object]>,
}

fn parse_encoding<'a>(doc: &'a Document, font: &'a Dictionary) -> Option<ParsedEncoding<'a>> {
    let Some(raw) = optional_entry(doc, font, b"Encoding").ok()? else {
        return Some(ParsedEncoding {
            base: None,
            differences: None,
        });
    };
    match doc.resolved(raw).ok()? {
        Object::Name(n) => Some(ParsedEncoding {
            base: Some(n.as_slice()),
            differences: None,
        }),
        Object::Dictionary(d) => {
            let base = match optional_entry(doc, d, b"BaseEncoding").ok()? {
                None => None,
                Some(value) => Some(doc.resolved(value).ok()?.as_name().ok()?),
            };
            let differences = match optional_entry(doc, d, b"Differences").ok()? {
                None => None,
                Some(value) => {
                    let entries = doc.resolved(value).ok()?.as_array().ok()?;
                    if entries.len() > MAX_DIFFERENCES_LEN {
                        return None;
                    }
                    Some(entries.as_slice())
                }
            };
            Some(ParsedEncoding { base, differences })
        }
        _ => None,
    }
}

fn apply_differences<'a>(
    doc: &'a Document,
    differences: Option<&'a [Object]>,
    mut set: impl FnMut(usize, &'a [u8]),
) -> Option<()> {
    let Some(entries) = differences else {
        return Some(());
    };
    let mut code: Option<usize> = None;
    for entry in entries {
        match doc.resolved(entry).ok()? {
            Object::Integer(next) => {
                let next = usize::try_from(*next).ok()?;
                if next > 255 {
                    return None;
                }
                code = Some(next);
            }
            Object::Name(glyph) => {
                let current = code?;
                if current > 255 {
                    return None;
                }
                set(current, glyph.as_slice());
                code = Some(current + 1);
            }
            _ => return None,
        }
    }
    Some(())
}

#[derive(Clone, Copy)]
enum PsBasePolicy {
    Embedded,
    Standard { symbolic: Option<&'static str> },
}

fn lookup_ps_glyph(font: &Font, glyph_name: &str) -> Option<u16> {
    if glyph_name == ".notdef" {
        return None;
    }
    let gid = font
        .glyph_by_name(glyph_name)
        .or_else(|| match glyph_name {
            "nbspace" | "nonbreakingspace" => font.glyph_by_name("space"),
            "sfthyphen" | "softhyphen" => font.glyph_by_name("hyphen"),
            _ => None,
        })?;
    let id = u16::try_from(gid.to_u32()).ok()?;
    (id != 0).then_some(id)
}

fn populate_builtin_ps(font: &Font, map: &mut [u16; 256]) -> Option<()> {
    match font.kind() {
        Kind::Type1(t1) => {
            let enc = t1.encoding()?;
            for (code, slot) in map.iter_mut().enumerate() {
                if let Some(gid) = enc.map(code as u8) {
                    let id = u16::try_from(gid.to_u32()).ok()?;
                    if id != 0 {
                        *slot = id;
                    }
                }
            }
            Some(())
        }
        Kind::Cff(cff, _) => {
            let enc = cff.encoding()?;
            for (code, slot) in map.iter_mut().enumerate() {
                if let Some(gid) = enc.map(code as u8) {
                    let id = u16::try_from(gid.to_u32()).ok()?;
                    if id != 0 {
                        *slot = id;
                    }
                }
            }
            Some(())
        }
        Kind::Sfnt(..) => {
            let outlines = font.outline_glyphs_with(GlyphSourceOrder::new(&[GlyphSource::Cff]));
            let enc = outlines.cff_font()?.encoding()?;
            for (code, slot) in map.iter_mut().enumerate() {
                if let Some(gid) = enc.map(code as u8) {
                    let id = u16::try_from(gid.to_u32()).ok()?;
                    if id != 0 {
                        *slot = id;
                    }
                }
            }
            Some(())
        }
    }
}

fn simple_ps_map(
    doc: &Document,
    font_dict: &Dictionary,
    font: &Font,
    policy: PsBasePolicy,
) -> Option<GlyphMap> {
    let parsed = parse_encoding(doc, font_dict)?;
    let mut map = Box::new([0u16; 256]);
    match (policy, parsed.base) {
        (
            PsBasePolicy::Standard {
                symbolic: Some(table),
            },
            None,
        ) => {
            fill_ps_table(font, table, &mut map);
        }
        (
            PsBasePolicy::Standard {
                symbolic: Some(table),
            },
            Some(base_name),
        ) => {
            // Match standard_type1_metrics / pdf.js / PDFium: Symbol and
            // ZapfDingbats keep their built-in encoding for standard Latin base names.
            named_encoding_table(base_name)?;
            fill_ps_table(font, table, &mut map);
        }
        (PsBasePolicy::Standard { symbolic: None }, None) => {
            fill_ps_table(font, STANDARD_ENCODING, &mut map);
        }
        (PsBasePolicy::Standard { symbolic: None }, Some(base_name)) => {
            fill_ps_table(font, named_encoding_table(base_name)?, &mut map);
        }
        (PsBasePolicy::Embedded, None) => {
            populate_builtin_ps(font, &mut map)?;
        }
        (PsBasePolicy::Embedded, Some(base_name)) => {
            fill_ps_table(font, named_encoding_table(base_name)?, &mut map);
        }
    }
    apply_differences(doc, parsed.differences, |code, glyph_bytes| {
        map[code] = std::str::from_utf8(glyph_bytes)
            .ok()
            .and_then(|glyph_name| lookup_ps_glyph(font, glyph_name))
            .unwrap_or(0);
    })?;
    Some(GlyphMap::Simple(map))
}

fn fill_ps_table(font: &Font, table: &str, map: &mut [u16; 256]) {
    for (code, glyph_name) in table.split_ascii_whitespace().enumerate().take(256) {
        if let Some(gid) = lookup_ps_glyph(font, glyph_name) {
            map[code] = gid;
        }
    }
}

// Resolve the PDF encoding, including /Differences, independently of the
// font's optional text-extraction CMap. Never accept a repaired encoding.
fn simple_truetype_map(doc: &Document, font_dict: &Dictionary, font: &Font) -> Option<GlyphMap> {
    let parsed = parse_encoding(doc, font_dict)?;
    let base_table = named_encoding_table(parsed.base?)?;
    let cmap = font.charmap();
    if !cmap.has_unicode() || cmap.unicode_is_symbol() {
        return None;
    }
    let mut names: [Option<&str>; 256] = [None; 256];
    for (code, glyph_name) in base_table.split_ascii_whitespace().enumerate().take(256) {
        names[code] = Some(glyph_name);
    }
    apply_differences(doc, parsed.differences, |code, glyph_bytes| {
        names[code] = std::str::from_utf8(glyph_bytes).ok();
    })?;
    let mut map = Box::new([0u16; 256]);
    for (code, glyph_name) in names.into_iter().enumerate() {
        let Some(glyph_name) = glyph_name else {
            continue;
        };
        if glyph_name == ".notdef" || glyph_name.contains('.') {
            continue;
        }
        let ch = match glyph_name {
            "nbspace" | "nonbreakingspace" => Some('\u{00a0}'),
            "sfthyphen" | "softhyphen" => Some('\u{00ad}'),
            _ => agl::name_to_char(glyph_name),
        };
        let Some(ch) = ch else {
            continue;
        };
        let fallback = match ch {
            '\u{a0}' => ' ',
            '\u{ad}' => '-',
            _ => ch,
        };
        if let Some(gid) = cmap.map_unicode(ch).or_else(|| cmap.map_unicode(fallback)) {
            map[code] = u16::try_from(gid.to_u32()).ok()?;
        }
    }
    Some(GlyphMap::Simple(map))
}

#[derive(Default)]
struct Pen {
    path: PathData,
    invalid: bool,
}

impl Pen {
    fn push(&mut self, verb: u8, coords: &[f32]) {
        if self.invalid
            || self.path.ops.len() >= MAX_PATH_OPS_PER_PATH
            || !coords.iter().all(|c| c.is_finite())
        {
            self.invalid = true;
            return;
        }
        self.path.ops.push(verb);
        self.path
            .coords
            .extend(coords.iter().copied().map(f64::from));
    }
}

impl PathSink for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.push(PATH_OP_MOVE_TO, &[x, y]);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.push(PATH_OP_LINE_TO, &[x, y]);
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.push(PATH_OP_QUAD_TO, &[a, b, x, y]);
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.push(PATH_OP_CURVE_TO, &[a, b, c, d, x, y]);
    }
    fn close(&mut self) {
        self.push(PATH_OP_CLOSE, &[]);
    }
}

#[cfg(test)]
#[path = "fonts_tests.rs"]
mod tests;
