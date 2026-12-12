//! A font's PDF widths position the next glyph. The font program supplies only
//! the outline, in its native units. Do not substitute Unicode from /ToUnicode
//! for glyph selection, including on pages with /ActualText.
use super::*;
use crate::{ByteSource, FontMetrics, PdfObjectSource, SourcePdf};
use lopdf::{dictionary, Dictionary, Document, Encoding};
use skrifa::{
    instance::{LocationRef, Size},
    outline::{DrawSettings, OutlineGlyphFormat, OutlinePen},
    raw::TableProvider,
    FontRef, GlyphId, MetadataProvider, Tag,
};
use std::{borrow::Cow, collections::HashMap};

const MAX_FONT_BYTES: usize = 8 * 1024 * 1024;
const MAX_FONTS: usize = 64;
const MAX_CID_MAP_BYTES: usize = 2 * 65_536;

pub(super) struct Fonts<'a> {
    selected: Vec<Font<'a>>,
    bytes_left: usize,
    definitions: usize,
}

struct Font<'a> {
    object: &'a Object,
    metrics: FontMetrics,
    program: Option<Program>,
}

struct Program {
    bytes: Cow<'static, [u8]>,
    units: f64,
    encoding: GlyphMap,
    outlines: HashMap<u16, Option<usize>>,
}

enum GlyphMap {
    Identity,
    Cid(Vec<u8>),
    Simple(Box<[u16; 256]>),
}

impl GlyphMap {
    fn glyph(&self, code: u16) -> Option<u16> {
        let id = match self {
            Self::Identity => code,
            Self::Cid(bytes) => {
                let i = usize::from(code) * 2;
                u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?])
            }
            Self::Simple(map) => *map.get(usize::from(code))?,
        };
        (id != 0).then_some(id)
    }
}

impl<'a> Fonts<'a> {
    pub(super) fn new() -> Self {
        Self {
            selected: Vec::new(),
            bytes_left: 24 * 1024 * 1024,
            definitions: 0,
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
                if descendant.has(b"W")
                    && !matches!(descendant.get_deref(b"W", doc), Ok(Object::Array(_)))
                {
                    return Err("invalid CID widths");
                }
                if descendant.has(b"DW")
                    && !matches!(
                        descendant.get_deref(b"DW", doc),
                        Ok(Object::Real(_) | Object::Integer(_))
                    )
                {
                    return Err("invalid CID default width");
                }
            }
            Some(b"Type1" | b"TrueType") => {
                if dict.has(b"Widths")
                    && !matches!(dict.get_deref(b"Widths", doc), Ok(Object::Array(v)) if v.len() <= 256)
                {
                    return Err("invalid simple font widths");
                }
            }
            _ => return Err("unsupported font"),
        }
        let metrics =
            crate::parse_font_metrics(doc, object).map_err(|_| "unsupported font metrics")?;
        let index = self.selected.len();
        self.selected.push(Font {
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
        let gid = program.encoding.glyph(code).ok_or("missing glyph")?;
        if let Some(entry) = program.outlines.get(&gid) {
            return Ok(entry.map(|i| (i, program.units)));
        }
        let path = program.path(gid).ok_or("invalid outline")?;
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

fn helvetica(base: &[u8]) -> Option<&'static [u8]> {
    Some(match base {
        b"Helvetica" => {
            include_bytes!("../../../../public/pdf/standard_fonts/LiberationSans-Regular.ttf")
        }
        b"Helvetica-Bold" => {
            include_bytes!("../../../../public/pdf/standard_fonts/LiberationSans-Bold.ttf")
        }
        b"Helvetica-Oblique" => {
            include_bytes!("../../../../public/pdf/standard_fonts/LiberationSans-Italic.ttf")
        }
        b"Helvetica-BoldOblique" => {
            include_bytes!("../../../../public/pdf/standard_fonts/LiberationSans-BoldItalic.ttf")
        }
        _ => return None,
    })
}

impl Program {
    fn load<S: ByteSource>(
        pdf: &SourcePdf<S>,
        font: &Dictionary,
        left: &mut usize,
    ) -> Option<Self> {
        let doc = &pdf.document;
        let subtype = name(doc, font, b"Subtype")?;
        let composite = subtype == b"Type0";
        let face = if composite {
            let child = descendant(doc, font)?;
            if name(doc, child, b"Subtype")? != b"CIDFontType2" {
                return None;
            }
            child
        } else {
            font
        };
        let bytes = if subtype == b"Type1" {
            if face.has(b"FontDescriptor") {
                let descriptor = face
                    .get_deref(b"FontDescriptor", doc)
                    .ok()?
                    .as_dict()
                    .ok()?;
                if descriptor.has(b"FontFile")
                    || descriptor.has(b"FontFile2")
                    || descriptor.has(b"FontFile3")
                {
                    return None;
                }
            }
            Cow::Borrowed(helvetica(name(doc, font, b"BaseFont")?)?)
        } else {
            let descriptor = face
                .get_deref(b"FontDescriptor", doc)
                .ok()?
                .as_dict()
                .ok()?;
            if !composite && descriptor.get_deref(b"Flags", doc).ok()?.as_i64().ok()? & 4 != 0 {
                return None;
            }
            Cow::Owned(stream_bytes(
                pdf,
                descriptor.get(b"FontFile2").ok()?,
                MAX_FONT_BYTES,
                left,
            )?)
        };
        let ttf = FontRef::new(&bytes).ok()?;
        if [b"COLR", b"CBDT", b"sbix", b"SVG ", b"fvar"]
            .iter()
            .any(|tag| ttf.table_data(Tag::new(tag)).is_some())
            || ttf.outline_glyphs().format() != Some(OutlineGlyphFormat::Glyf)
        {
            return None;
        }
        let units = ttf.head().ok()?.units_per_em();
        if !(16..=16384).contains(&units) {
            return None;
        }
        let encoding = if composite {
            match face.get(b"CIDToGIDMap") {
                Err(_) => GlyphMap::Identity,
                Ok(raw) => match doc.resolved(raw).ok()? {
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
            }
        } else {
            simple_map(doc, font, &ttf, subtype == b"Type1")?
        };
        Some(Self {
            bytes,
            units: f64::from(units),
            encoding,
            outlines: HashMap::new(),
        })
    }

    fn path(&self, id: u16) -> Option<PathData> {
        let font = FontRef::new(&self.bytes).ok()?;
        let glyphs = font.outline_glyphs();
        let glyph = glyphs.get(GlyphId::new(u32::from(id)))?;
        let mut pen = Pen::default();
        glyph
            .draw(
                DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                &mut pen,
            )
            .ok()?;
        (!pen.invalid).then_some(pen.path)
    }
}

// Resolve the PDF encoding, including /Differences, independently of the
// font's optional text-extraction CMap. Never accept a repaired encoding.
fn simple_map(
    doc: &Document,
    font: &Dictionary,
    ttf: &FontRef<'_>,
    standard: bool,
) -> Option<GlyphMap> {
    let mut dict = dictionary! { "Type" => "Font" };
    let mut has_differences = false;
    if font.has(b"Encoding") {
        let encoding = font.get_deref(b"Encoding", doc).ok()?;
        let base = match encoding {
            Object::Name(n) => n.as_slice(),
            Object::Dictionary(d) => {
                if d.has(b"Differences") {
                    let entries = d.get(b"Differences").ok()?.as_array().ok()?;
                    if entries.len() > 512 {
                        return None;
                    }
                    has_differences = true;
                }
                match d.get(b"BaseEncoding") {
                    Ok(value) => value.as_name().ok()?,
                    Err(_) if standard => b"StandardEncoding",
                    _ => return None,
                }
            }
            _ => return None,
        };
        if !matches!(
            base,
            b"WinAnsiEncoding" | b"MacRomanEncoding" | b"StandardEncoding"
        ) {
            return None;
        }
        dict.set("Encoding", encoding.clone());
    } else if !standard {
        return None;
    }
    let encoding = dict.get_font_encoding_with_limit(doc, 0).ok()?;
    if has_differences != matches!(encoding, Encoding::Differences(_)) {
        return None;
    }
    let cmap = ttf.charmap();
    if !cmap.has_map() || cmap.is_symbol() {
        return None;
    }
    let mut map = Box::new([0; 256]);
    for code in 0..=u8::MAX {
        let Ok(text) = encoding.bytes_to_string(&[code]) else {
            continue;
        };
        let mut chars = text.chars();
        let Some(ch) = chars.next() else {
            continue;
        };
        if chars.next().is_some() || ch == char::REPLACEMENT_CHARACTER {
            continue;
        }
        let fallback = match ch {
            '\u{a0}' => ' ',
            '\u{ad}' => '-',
            _ => ch,
        };
        if let Some(gid) = cmap.map(ch).or_else(|| cmap.map(fallback)) {
            map[usize::from(code)] = u16::try_from(gid.to_u32()).ok()?;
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

impl OutlinePen for Pen {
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
