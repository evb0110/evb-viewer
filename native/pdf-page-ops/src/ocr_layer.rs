//! Searchable OCR layer for a whole document in one incremental revision.
//!
//! Each instruction names a target page and the structured layer recognition
//! read on the raster of that page: its blocks, lines and words with their
//! boxes in raster pixels. The writer removes any previous invisible text from
//! the target page (EVB layers by their marker, other producers' hidden text
//! objects by their rendering mode), maps the raster into the target page
//! view, and appends one invisible, marked content stream that draws every
//! word over its box in Tesseract's glyphless font.
//!
//! `ocr-text-visibility` reports, before OCR runs, what that removal would
//! find on each page, so page selection and the writer read text one way. It
//! also reads layers earlier versions copied from Tesseract's own page PDFs.

use super::*;
use lopdf::content::{Content, Operation as ContentOperation};
use serde::Serialize;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt::Write as _;
#[cfg(test)]
use std::path::{Path, PathBuf};

#[path = "ocr_correction.rs"]
pub(crate) mod correction;
#[path = "ocr_layer_drawn.rs"]
pub mod drawn;
#[path = "ocr_layer_layout.rs"]
pub(crate) mod layout;
#[path = "ocr_layer_visibility.rs"]
pub(crate) mod visibility;

use visibility::{
    load_page_annots_array_only, load_page_visibility_objects, resolve_sparse_requested_pages,
    SparsePageResolution,
};
#[cfg(test)]
pub(crate) use visibility::{ocr_text_visibility_from_source, OcrTextVisibilitySession};
pub(crate) use visibility::{OcrLayerLine, PageCover};
#[cfg(test)]
use visibility::{
    OcrPageTextVisibility, OcrTextVisibilityReport, MAX_OCR_PAGE_FORM_VISITS,
    OCR_TEXT_VISIBILITY_FORMAT, OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
};

/// One page's serialized structured layer. Recognition writes a few hundred
/// bytes per word, so the bound keeps a damaged or unexpected file from being
/// read whole.
pub(crate) const MAX_OCR_PAGE_LAYER_BYTES: u64 = 16 * 1024 * 1024;
/// Desktop streaming finalization writes at most this many pages per
/// incremental batch onto the single staged output file so memory stays bounded
/// on multi-hundred-page documents while sharing one deduplicated OCR font.
const OCR_STREAMING_BATCH_PAGES: usize = 64;
/// Glyphless Type0 fonts a write fingerprints at most while it looks for the
/// document's shared OCR font.
const MAX_SHARED_FONT_CANDIDATES: usize = 16;
/// The smallest font size and horizontal scale a word is drawn with:
/// `number_object` writes a value within 10^-6 of zero as `0`, and `0 Tf` or
/// `0 Tz` draws nothing a reader can select or place.
const MIN_OCR_SHOW_NUMBER: f64 = 0.001;
/// Operations one page's layer may draw, and the bytes they may encode to. A
/// dense page draws tens of thousands; a right-to-left word draws three per
/// code, so a layer the JSON limit admits could otherwise build a stream past
/// the `MAX_OCR_CONTENT_STREAM_BYTES` its readers decode. The layer stops at
/// either bound while it is built.
const MAX_OCR_LAYER_OPERATIONS: usize = 1_000_000;
const MAX_OCR_LAYER_CONTENT_BYTES: usize = MAX_OCR_CONTENT_STREAM_BYTES / 2;
/// Private versioned codebook lookup hint stored on companion Type0 font
/// dictionaries; reuse is always confirmed by `font_graph_fingerprint`.
const OCR_COMPANION_FONT_KEY: &[u8] = b"EVBOcrCompanionDigest";
const OCR_COMPANION_RECIPE_VERSION: &str = "v1";
/// Private property marking word-scoped `/Span /ActualText` wrappers emitted
/// for mirrored astral companion words.
const OCR_WORD_SPAN_PROPERTY: &[u8] = b"EVBOcrWord";
/// Private marked-content tag wrapping a block's `BT ... ET` with semantic role
/// and table-cell metadata, and marked-content point marking an intra-block
/// paragraph break (e.g. hOCR `ocr_par`).
pub(crate) const OCR_BLOCK_MARKED_TAG: &[u8] = b"EVBOcrBlock";
pub(crate) const OCR_PARAGRAPH_BREAK_TAG: &[u8] = b"EVBOcrPar";
pub(crate) const OCR_MAX_TABLE_ROWS: u32 = 256;
pub(crate) const OCR_MAX_TABLE_COLS: u32 = 64;
const MAX_COMPANION_TO_UNICODE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrTextLayerFile<S> {
    #[serde(
        deserialize_with = "deserialize_collection",
        bound(deserialize = "S: Deserialize<'de>")
    )]
    pub(crate) pages: Vec<OcrTextLayerPage<S>>,
    /// Which existing hidden text streams to strip before writing the new EVB layer.
    /// Defaults to `StripHiddenText::All` for wire compatibility.
    #[serde(default)]
    pub(crate) strip_hidden_text: StripHiddenText,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrTextLayerPage<S> {
    /// One-based page number in the target document.
    pub(crate) page_number: u32,
    /// The page's serialized `OcrStructuredPageLayer`: its path on desktop,
    /// its index among the request's page layers in the browser.
    pub(crate) source: S,
}

/// An optional field present with a value: absent reads as `None` through
/// `#[serde(default)]`, and `null` is refused, as the TypeScript contract
/// refuses it.
fn deserialize_present<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// The reading direction of a word or line, as hOCR's `dir` gives it.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum OcrTextDirection {
    Ltr,
    Rtl,
}

/// What recognition read on one page raster, as `@contracts/ocrStructuredPageLayer`
/// sends it: the raster's size, how its pixels map back to the rendered page,
/// and its blocks, lines and words in recognition order.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrStructuredPageLayer {
    /// The raster recognition read, which is the size of the rendered page
    /// unless `rendered_width_px`/`rendered_height_px` record a different
    /// pre-turn rendered raster (e.g. after a 90°/270° orientation turn).
    pub(crate) raster_width_px: f64,
    pub(crate) raster_height_px: f64,
    /// Size of the rendered PDF page raster when `preprocess_inverse` maps the
    /// recognition raster into a different pixel geometry (e.g. 90°/270° turn).
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) rendered_width_px: Option<f64>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) rendered_height_px: Option<f64>,
    /// `[a, b, c, d, e, f]` mapping the raster's pixels back to the rendered
    /// page's (`x' = a x + c y + e`, `y' = b x + d y + f`, y down), present
    /// when preprocessing moved them.
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) preprocess_inverse: Option<[f64; 6]>,
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) blocks: Vec<OcrStructuredBlock>,
    #[serde(skip)]
    pub(crate) has_bmp_words: bool,
    #[serde(skip)]
    pub(crate) has_astral_words: bool,
}

/// Semantic role assigned to an OCR text block for layout-preserving exports.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum OcrBlockRole {
    Body,
    Heading,
    Table,
    Note,
    Caption,
    Header,
    Footer,
    Aside,
}

impl OcrBlockRole {
    pub(crate) fn pdf_name(self) -> &'static [u8] {
        match self {
            Self::Body => b"Body",
            Self::Heading => b"Heading",
            Self::Table => b"Table",
            Self::Note => b"Note",
            Self::Caption => b"Caption",
            Self::Header => b"Header",
            Self::Footer => b"Footer",
            Self::Aside => b"Aside",
        }
    }

    pub(crate) fn from_pdf_name(name: &[u8]) -> Option<Self> {
        match name {
            b"Body" => Some(Self::Body),
            b"Heading" => Some(Self::Heading),
            b"Table" => Some(Self::Table),
            b"Note" => Some(Self::Note),
            b"Caption" => Some(Self::Caption),
            b"Header" => Some(Self::Header),
            b"Footer" => Some(Self::Footer),
            b"Aside" => Some(Self::Aside),
            _ => None,
        }
    }
}

/// Grid coordinates of a table cell carried by a `Table` OCR block.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrTableCellLocation {
    pub(crate) table_id: u32,
    pub(crate) row: u32,
    pub(crate) col: u32,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) row_span: Option<u32>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) col_span: Option<u32>,
}

impl OcrTableCellLocation {
    pub(crate) fn is_valid(self) -> bool {
        let row_span = self.row_span.unwrap_or(1);
        let col_span = self.col_span.unwrap_or(1);
        (self.table_id as usize) <= MAX_COLLECTION_ITEMS
            && self.row < OCR_MAX_TABLE_ROWS
            && self.col < OCR_MAX_TABLE_COLS
            && row_span >= 1
            && col_span >= 1
            && self.row.saturating_add(row_span) <= OCR_MAX_TABLE_ROWS
            && self.col.saturating_add(col_span) <= OCR_MAX_TABLE_COLS
    }
}

/// One of Tesseract's text blocks; the layer draws each as one text object.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrStructuredBlock {
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) role: Option<OcrBlockRole>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) heading_level: Option<u8>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) table_cell: Option<OcrTableCellLocation>,
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) lines: Vec<OcrStructuredLine>,
}

/// hOCR's `baseline`: `y = slope * x + intercept` from the bottom left corner
/// of the line's box, in raster pixels, y down.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrLineBaseline {
    pub(crate) slope: f64,
    pub(crate) intercept: f64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrStructuredLine {
    /// `[left, top, right, bottom]` in raster pixels.
    pub(crate) bbox: [f64; 4],
    pub(crate) direction: OcrTextDirection,
    /// The baseline of an upright line. A line has a baseline or a text
    /// angle, or neither when Tesseract could not fit one.
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) baseline: Option<OcrLineBaseline>,
    /// hOCR's `textangle`: degrees the line is turned counterclockwise.
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) text_angle: Option<f64>,
    /// True when this line starts a new paragraph within the same block.
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) paragraph_break: Option<bool>,
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) words: Vec<OcrStructuredWord>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrStructuredWord {
    /// The recognized text, never empty and without surrounding white space.
    pub(crate) text: String,
    /// `[left, top, right, bottom]` of the word's ink in raster pixels.
    pub(crate) bbox: [f64; 4],
    pub(crate) direction: OcrTextDirection,
    /// A space follows the word in the layer's text, so readers separate it
    /// from the next word.
    pub(crate) space_after: bool,
}

fn word_has_astral(text: &str) -> bool {
    text.chars().any(|character| character as u32 > 0xFFFF)
}

impl OcrStructuredPageLayer {
    pub(crate) fn has_words(&self) -> bool {
        !self.blocks.is_empty()
    }

    /// The checks every host's layer passes before anything is written.
    pub(crate) fn validate(&mut self) -> Result<()> {
        let invalid = |detail: &str| -> Box<dyn Error> {
            domain_error(
                NativeErrorCode::InvalidRequest,
                format!("OCR page layer {detail}"),
            )
        };
        let (width, height) = (self.raster_width_px, self.raster_height_px);
        if !(crate::split_pages::is_instruction_number(width)
            && crate::split_pages::is_instruction_number(height)
            && width >= 1.0
            && height >= 1.0)
        {
            return Err(invalid(
                "raster dimensions must be at least one pixel and in range",
            ));
        }
        if let Some(inverse) = self.preprocess_inverse {
            if !inverse
                .iter()
                .all(|value| crate::split_pages::is_instruction_number(*value))
                || (inverse[0] * inverse[3] - inverse[1] * inverse[2]).abs() <= 1e-12
            {
                return Err(invalid(
                    "preprocessing inverse must be a finite, in-range invertible affine matrix",
                ));
            }
        }
        match (self.rendered_width_px, self.rendered_height_px) {
            (None, None) => {}
            (Some(rendered_w), Some(rendered_h)) => {
                if !(crate::split_pages::is_instruction_number(rendered_w)
                    && crate::split_pages::is_instruction_number(rendered_h)
                    && rendered_w >= 1.0
                    && rendered_h >= 1.0)
                {
                    return Err(invalid(
                        "rendered raster dimensions must be at least one pixel and in range",
                    ));
                }
                if self.preprocess_inverse.is_none() {
                    return Err(invalid(
                        "rendered raster dimensions require a preprocessing inverse",
                    ));
                }
            }
            _ => {
                return Err(invalid(
                    "rendered raster dimensions must be declared together",
                ));
            }
        }
        let fits = |bbox: &[f64; 4]| {
            let [left, top, right, bottom] = *bbox;
            bbox.iter().all(|value| value.is_finite())
                && 0.0 <= left
                && left < right
                && right <= width
                && 0.0 <= top
                && top < bottom
                && bottom <= height
        };
        let mut has_bmp_words = false;
        let mut has_astral_words = false;
        for block in &self.blocks {
            if let Some(level) = block.heading_level {
                if block.role != Some(OcrBlockRole::Heading) || !(1..=3).contains(&level) {
                    return Err(invalid(
                        "only heading blocks may declare a heading level from 1 to 3",
                    ));
                }
            }
            if let Some(cell) = block.table_cell {
                if block.role != Some(OcrBlockRole::Table) || !cell.is_valid() {
                    return Err(invalid(
                        "only table blocks may declare a valid in-bounds table cell",
                    ));
                }
            }
            if block.lines.is_empty() {
                return Err(invalid("blocks must hold at least one line"));
            }
            for line in &block.lines {
                if line.words.is_empty() {
                    return Err(invalid("lines must hold at least one word"));
                }
                if !fits(&line.bbox) {
                    return Err(invalid("line boxes must fit the recognition raster"));
                }
                match (line.baseline, line.text_angle) {
                    (Some(_), Some(_)) => {
                        return Err(invalid("lines carry a baseline or a text angle, not both"))
                    }
                    (Some(baseline), None)
                        if !(crate::split_pages::is_instruction_number(baseline.slope)
                            && crate::split_pages::is_instruction_number(baseline.intercept)) =>
                    {
                        return Err(invalid("baselines must be finite and in range"))
                    }
                    (None, Some(angle)) if !(angle.is_finite() && angle.abs() <= 360.0) => {
                        return Err(invalid("text angles must be finite degrees"))
                    }
                    _ => {}
                }
                for word in &line.words {
                    if word.text.is_empty() || word.text.trim() != word.text {
                        return Err(invalid(
                            "words must hold text without surrounding white space or control characters",
                        ));
                    }
                    let mut astral = false;
                    for character in word.text.chars() {
                        if character.is_control() {
                            return Err(invalid(
                                "words must hold text without surrounding white space or control characters",
                            ));
                        }
                        if character as u32 > 0xFFFF {
                            astral = true;
                        }
                    }
                    if astral {
                        has_astral_words = true;
                    } else {
                        has_bmp_words = true;
                    }
                    if !fits(&word.bbox) {
                        return Err(invalid("word boxes must fit the recognition raster"));
                    }
                }
            }
        }
        self.has_bmp_words = has_bmp_words;
        self.has_astral_words = has_astral_words;
        Ok(())
    }
}

/// Reads and validates a page's serialized layer.
pub(crate) fn parse_ocr_page_layer(bytes: &[u8], label: &str) -> Result<OcrStructuredPageLayer> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_OCR_PAGE_LAYER_BYTES {
        return Err(ocr_page_layer_length_error(bytes.len() as u64, label));
    }
    let mut layer: OcrStructuredPageLayer = serde_json::from_slice(bytes).map_err(|error| {
        domain_error(
            NativeErrorCode::InvalidRequest,
            format!("OCR page layer {label} is not a structured layer: {error}"),
        )
    })?;
    layer.validate()?;
    Ok(layer)
}

pub(crate) fn ocr_page_layer_length_error(
    length: u64,
    source: impl std::fmt::Display,
) -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::TooLarge,
        format!(
            "OCR page layer must be between 1 and {MAX_OCR_PAGE_LAYER_BYTES} bytes ({length} bytes): {source}"
        ),
    )
}

#[cfg(test)]
fn load_ocr_page_layer(path: &Path) -> Result<OcrStructuredPageLayer> {
    let length = fs::metadata(path)
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?
        .len();
    if length == 0 || length > MAX_OCR_PAGE_LAYER_BYTES {
        return Err(ocr_page_layer_length_error(length, path.display()));
    }
    let bytes =
        fs::read(path).map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    parse_ocr_page_layer(&bytes, &path.display().to_string())
}

/// Tesseract 5.5.3's glyphless `pdf.ttf`, the font its own page PDFs embed:
/// two glyphs, an empty `.notdef` and one blank 500-unit advance.
const TESSERACT_PDF_TTF: &[u8] = include_bytes!("tesseract/pdf.ttf");
/// The ToUnicode CMap Tesseract writes beside it: every code is its own UTF-16 unit.
const TESSERACT_TO_UNICODE: &[u8] = b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo\n<<\n  /Registry (Adobe)\n  /Ordering (UCS)\n  /Supplement 0\n>> def\n/CMapName /Adobe-Identify-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n1 beginbfrange\n<0000> <FFFF> <0000>\nendbfrange\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n";
/// Tesseract's `CIDToGIDMap`, which sends every code to glyph 1, as the
/// pinned engine (`evb-tesseract-5.5.3-r3`) deflates it with its zlib.
const TESSERACT_CID_TO_GID_MAP: [u8; 210] = [
    0x78, 0x9c, 0xec, 0xc2, 0x01, 0x09, 0x00, 0x00, 0x00, 0x02, 0xa0, 0xfa, 0x7f, 0xba, 0x21, 0x89,
    0xa6, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x80, 0x7b, 0x03, 0x00, 0x00, 0xff, 0xff, 0xec, 0xc2, 0x01, 0x0d, 0x00, 0x00, 0x00, 0xc2, 0x20,
    0xdf, 0xbf, 0xb4, 0x45, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0xeb, 0x00, 0x00, 0x00, 0xff, 0xff, 0xec, 0xc2, 0x01, 0x0d, 0x00,
    0x00, 0x00, 0xc2, 0x20, 0xdf, 0xbf, 0xb4, 0x45, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xeb, 0x00, 0x00, 0x00, 0xff, 0xff, 0xed,
    0xc2, 0x01, 0x0d, 0x00, 0x00, 0x00, 0xc2, 0x20, 0xdf, 0xbf, 0xb4, 0x45, 0x18, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xeb, 0x00, 0xff,
    0x00, 0x10,
];
/// Every code advances 500 of the font's 1000 units, from a descent of -1 to
/// an ascent of 1000, as Tesseract's `FontDescriptor` and `/DW` declare.
pub(crate) const OCR_FONT_ADVANCE: f64 = 500.0;
pub(crate) const OCR_FONT_ASCENT: f64 = 1000.0;
pub(crate) const OCR_FONT_DESCENT: f64 = -1.0;

/// Adds the font object graph Tesseract 5.5.3 writes into its page PDFs: the
/// same dictionaries, values and stream bytes, so `font_graph_fingerprint`
/// gives a layer this writer appends and a layer copied from a Tesseract page
/// PDF one fingerprint, and a document holds one copy. Returns the Type0 font.
pub(crate) fn add_tesseract_font(document: &mut Document) -> ObjectId {
    let raw_stream = |dict: Dictionary, content: &[u8]| {
        let mut stream = Stream::new(dict, content.to_vec());
        // These bytes are Tesseract's; a revision must not recompress them.
        stream.allows_compression = false;
        stream
    };
    let cid_to_gid_map = document.add_object(raw_stream(
        dictionary! { "Filter" => "FlateDecode" },
        &TESSERACT_CID_TO_GID_MAP,
    ));
    let to_unicode = document.add_object(raw_stream(dictionary! {}, TESSERACT_TO_UNICODE));
    let font_file = document.add_object(raw_stream(
        dictionary! { "Length1" => TESSERACT_PDF_TTF.len() as i64 },
        TESSERACT_PDF_TTF,
    ));
    let descriptor = document.add_object(dictionary! {
        "Ascent" => 1000,
        "CapHeight" => 1000,
        "Descent" => -1,
        "Flags" => 5,
        "FontBBox" => vec![0.into(), 0.into(), 500.into(), 1000.into()],
        "FontFile2" => font_file,
        "FontName" => "GlyphLessFont",
        "ItalicAngle" => 0,
        "StemV" => 80,
        "Type" => "FontDescriptor",
    });
    let cid_font = document.add_object(dictionary! {
        "BaseFont" => "GlyphLessFont",
        "CIDToGIDMap" => cid_to_gid_map,
        "CIDSystemInfo" => dictionary! {
            "Ordering" => Object::string_literal("Identity"),
            "Registry" => Object::string_literal("Adobe"),
            "Supplement" => 0,
        },
        "FontDescriptor" => descriptor,
        "Subtype" => "CIDFontType2",
        "Type" => "Font",
        "DW" => 500,
    });
    document.add_object(dictionary! {
        "BaseFont" => "GlyphLessFont",
        "DescendantFonts" => vec![cid_font.into()],
        "Encoding" => "Identity-H",
        "Subtype" => "Type0",
        "ToUnicode" => to_unicode,
        "Type" => "Font",
    })
}

/// The fingerprint of `add_tesseract_font`'s graph.
fn tesseract_font_fingerprint() -> [u8; 32] {
    let mut document = Document::with_version("1.5");
    let font = add_tesseract_font(&mut document);
    font_graph_fingerprint(&document, None, &Object::Reference(font))
        .expect("Tesseract's font graph fits the fingerprint bounds")
}

/// Deterministic 2-byte `Identity-H` codebook for one page's astral-containing
/// words (sorted distinct scalars, including U+0020 when any astral-containing
/// word has `space_after`, assigned dense CIDs `<0001>`..=`N`).
struct CompanionCodebook {
    scalars: Vec<char>,
    char_to_cid: HashMap<char, u16>,
    digest: String,
}

impl CompanionCodebook {
    fn from_layer(layer: &OcrStructuredPageLayer) -> Result<Option<Self>> {
        if !layer.has_astral_words {
            return Ok(None);
        }
        let mut distinct = BTreeSet::new();
        for block in &layer.blocks {
            for line in &block.lines {
                for word in &line.words {
                    if !word_has_astral(&word.text) {
                        continue;
                    }
                    distinct.extend(word.text.chars());
                    if word.space_after {
                        distinct.insert(' ');
                    }
                }
            }
        }
        if distinct.is_empty() {
            return Ok(None);
        }
        let scalars: Vec<char> = distinct.into_iter().collect();
        if u16::try_from(scalars.len()).is_err() {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "OCR page astral companion codebook exceeds {} distinct scalars ({})",
                    u16::MAX,
                    scalars.len()
                ),
            ));
        }
        let mut char_to_cid = HashMap::with_capacity(scalars.len());
        for (index, &character) in scalars.iter().enumerate() {
            char_to_cid.insert(character, (index + 1) as u16);
        }
        let digest = companion_codebook_digest(&scalars);
        Ok(Some(Self {
            scalars,
            char_to_cid,
            digest,
        }))
    }

    fn cid(&self, character: char) -> Option<u16> {
        self.char_to_cid.get(&character).copied()
    }

    /// Compact `CIDToGIDMap`: entries `0..=N` mapping CID 0 to `.notdef` (0)
    /// and every used CID `1..=N` to blank glyph 1.
    fn cid_to_gid_map(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity((self.scalars.len() + 1) * 2);
        bytes.extend_from_slice(&0u16.to_be_bytes());
        for _ in 0..self.scalars.len() {
            bytes.extend_from_slice(&1u16.to_be_bytes());
        }
        bytes
    }

    /// Canonical `bfchar` `/ToUnicode` CMap with `<0000> <FFFF>` codespace,
    /// blocks of at most 100 entries starting at `<0001>`, and no BOM.
    fn to_unicode_cmap(&self) -> Vec<u8> {
        let mut cmap = String::from(
            "/CIDInit /ProcSet findresource begin\n\
             12 dict begin\n\
             begincmap\n\
             /CIDSystemInfo\n\
             <<\n\
               /Registry (Adobe)\n\
               /Ordering (UCS)\n\
               /Supplement 0\n\
             >> def\n\
             /CMapName /EVBOcrAstral-UCS def\n\
             /CMapType 2 def\n\
             1 begincodespacerange\n\
             <0000> <FFFF>\n\
             endcodespacerange\n",
        );
        for (chunk_index, chunk) in self.scalars.chunks(100).enumerate() {
            let _ = writeln!(cmap, "{} beginbfchar", chunk.len());
            let base_cid = chunk_index * 100 + 1;
            for (offset, &character) in chunk.iter().enumerate() {
                let cid = (base_cid + offset) as u16;
                let mut units = [0u16; 2];
                let encoded = character.encode_utf16(&mut units);
                let _ = write!(cmap, "<{cid:04X}> <");
                for unit in encoded {
                    let _ = write!(cmap, "{unit:04X}");
                }
                cmap.push_str(">\n");
            }
            cmap.push_str("endbfchar\n");
        }
        cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
        cmap.into_bytes()
    }
}

fn companion_codebook_digest(scalars: &[char]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"EVBOcrCompanionCodebook:");
    hasher.update(OCR_COMPANION_RECIPE_VERSION.as_bytes());
    hasher.update([0u8]);
    hasher.update((scalars.len() as u64).to_le_bytes());
    for &character in scalars {
        hasher.update((character as u32).to_le_bytes());
    }
    let mut digest = format!("{OCR_COMPANION_RECIPE_VERSION}:");
    for byte in hasher.finalize() {
        let _ = write!(digest, "{byte:02x}");
    }
    digest
}

/// Adds a compact 2-byte `Identity-H` companion Type0 font for `codebook`,
/// reusing Tesseract's glyphless TrueType program and metrics (`/DW 500`) with
/// deterministic raw stream bytes so `font_graph_fingerprint` confirms reuse.
fn add_companion_font(document: &mut Document, codebook: &CompanionCodebook) -> ObjectId {
    let raw_stream = |dict: Dictionary, content: Vec<u8>| {
        let mut stream = Stream::new(dict, content);
        stream.allows_compression = false;
        stream
    };
    let cid_to_gid_map = document.add_object(raw_stream(dictionary! {}, codebook.cid_to_gid_map()));
    let to_unicode = document.add_object(raw_stream(dictionary! {}, codebook.to_unicode_cmap()));
    let font_file = document.add_object(raw_stream(
        dictionary! { "Length1" => TESSERACT_PDF_TTF.len() as i64 },
        TESSERACT_PDF_TTF.to_vec(),
    ));
    let descriptor = document.add_object(dictionary! {
        "Ascent" => 1000,
        "CapHeight" => 1000,
        "Descent" => -1,
        "Flags" => 5,
        "FontBBox" => vec![0.into(), 0.into(), 500.into(), 1000.into()],
        "FontFile2" => font_file,
        "FontName" => "GlyphLessFont",
        "ItalicAngle" => 0,
        "StemV" => 80,
        "Type" => "FontDescriptor",
    });
    let cid_font = document.add_object(dictionary! {
        "BaseFont" => "GlyphLessFont",
        "CIDToGIDMap" => cid_to_gid_map,
        "CIDSystemInfo" => dictionary! {
            "Ordering" => Object::string_literal("Identity"),
            "Registry" => Object::string_literal("Adobe"),
            "Supplement" => 0,
        },
        "FontDescriptor" => descriptor,
        "Subtype" => "CIDFontType2",
        "Type" => "Font",
        "DW" => 500,
    });
    document.add_object(dictionary! {
        "BaseFont" => "GlyphLessFont",
        "DescendantFonts" => vec![cid_font.into()],
        "Encoding" => "Identity-H",
        "Subtype" => "Type0",
        "ToUnicode" => to_unicode,
        "Type" => "Font",
        "EVBOcrCompanionDigest" => Object::string_literal(codebook.digest.as_str()),
    })
}

fn companion_font_fingerprint(codebook: &CompanionCodebook) -> [u8; 32] {
    let mut document = Document::with_version("1.5");
    let font = add_companion_font(&mut document, codebook);
    font_graph_fingerprint(&document, None, &Object::Reference(font))
        .expect("companion font graph fits the fingerprint bounds")
}

/// Shares OCR fonts across pages and streaming incremental batches: each
/// verified font graph fingerprint's shared object in the document, and the
/// fingerprints of base fonts read once per object.
#[derive(Default)]
pub(crate) struct OcrFontCache {
    pub(crate) shared_fonts: HashMap<[u8; 32], ObjectId>,
    fingerprints: HashMap<ObjectId, Option<[u8; 32]>>,
    companion_fingerprints: HashMap<String, [u8; 32]>,
    searched_companion_fingerprints: HashSet<[u8; 32]>,
    companion_candidates_by_digest: HashMap<Vec<u8>, Vec<ObjectId>>,
    companion_candidates_indexed: bool,
    tesseract: Option<[u8; 32]>,
    bmp_seeded: bool,
}

impl OcrFontCache {
    pub(crate) fn tesseract_fingerprint(&mut self) -> [u8; 32] {
        *self
            .tesseract
            .get_or_insert_with(tesseract_font_fingerprint)
    }

    fn companion_fingerprint(&mut self, codebook: &CompanionCodebook) -> [u8; 32] {
        if let Some(&fingerprint) = self.companion_fingerprints.get(&codebook.digest) {
            return fingerprint;
        }
        let fingerprint = companion_font_fingerprint(codebook);
        self.companion_fingerprints
            .insert(codebook.digest.clone(), fingerprint);
        fingerprint
    }

    pub(crate) fn fingerprint(
        &mut self,
        document: &Document,
        structural: Option<StructuralSource<'_>>,
        font: ObjectId,
    ) -> Option<[u8; 32]> {
        *self.fingerprints.entry(font).or_insert_with(|| {
            font_graph_fingerprint(document, structural, &Object::Reference(font))
        })
    }
}

pub(crate) struct OcrCompanionPageFont {
    name: Vec<u8>,
    codebook: CompanionCodebook,
}

pub(crate) struct OcrPageFonts {
    bmp: Option<Vec<u8>>,
    companion: Option<OcrCompanionPageFont>,
}

fn font_dict_name<'a>(dict: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    dict.get(key).and_then(Object::as_name).ok()
}

/// Finds a pre-existing companion font matching `codebook` in the cache or
/// base document, using `OCR_COMPANION_FONT_KEY` as a lookup hint and
/// confirming structural identity with `font_graph_fingerprint`.
fn find_shared_companion_font(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    codebook: &CompanionCodebook,
    font_cache: &mut OcrFontCache,
) -> ([u8; 32], Option<ObjectId>) {
    let expected = font_cache.companion_fingerprint(codebook);
    if let Some(&id) = font_cache.shared_fonts.get(&expected) {
        return (expected, Some(id));
    }
    if !font_cache.searched_companion_fingerprints.insert(expected) {
        return (expected, None);
    }
    if !font_cache.companion_candidates_indexed {
        font_cache.companion_candidates_indexed = true;
        for (&id, object) in &incremental.previous_document.objects {
            let Ok(dict) = object.as_dict() else {
                continue;
            };
            if font_dict_name(dict, b"Subtype") != Some(b"Type0".as_slice())
                || font_dict_name(dict, b"BaseFont") != Some(b"GlyphLessFont".as_slice())
            {
                continue;
            }
            let Ok(digest) = dict.get(OCR_COMPANION_FONT_KEY).and_then(Object::as_str) else {
                continue;
            };
            let entry = font_cache
                .companion_candidates_by_digest
                .entry(digest.to_vec())
                .or_default();
            if entry.len() < MAX_SHARED_FONT_CANDIDATES {
                entry.push(id);
            }
        }
    }
    let Some(candidates) = font_cache
        .companion_candidates_by_digest
        .get(codebook.digest.as_bytes())
        .cloned()
    else {
        return (expected, None);
    };
    for id in candidates {
        if font_cache.fingerprint(&incremental.previous_document, structural, id) == Some(expected)
        {
            font_cache.shared_fonts.insert(expected, id);
            return (expected, Some(id));
        }
    }
    (expected, None)
}

/// Names the OCR font(s) `layer` requires in `page_id`'s resources and removes
/// stale `EVBOcr_*` aliases that only removed EVB layers selected.
pub(crate) fn name_ocr_fonts(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_id: ObjectId,
    stripped: &StrippedOcrText,
    layer: &OcrStructuredPageLayer,
    font_cache: &mut OcrFontCache,
) -> Result<OcrPageFonts> {
    let codebook = CompanionCodebook::from_layer(layer)?;
    let mut resources = page_resources(&incremental.new_document, page_id)?;
    let mut fonts = resources
        .get(b"Font")
        .ok()
        .and_then(|fonts| fonts.as_dict().ok())
        .cloned()
        .unwrap_or_default();

    let bmp_setup = if layer.has_bmp_words {
        seed_ocr_font_cache(incremental, structural, font_cache);
        let tesseract = font_cache.tesseract_fingerprint();
        let shared = font_cache.shared_fonts.get(&tesseract).copied();
        let mut named = None;
        for (name, font) in fonts.iter() {
            let Ok(id) = font.as_reference() else {
                continue;
            };
            if !name.starts_with(b"EVBOcr_") {
                continue;
            }
            if Some(id) == shared
                || (incremental.previous_document.has_object(id)
                    && !incremental
                        .previous_document
                        .get_dictionary(id)
                        .is_ok_and(|dict| dict.has(OCR_COMPANION_FONT_KEY))
                    && font_cache.fingerprint(&incremental.previous_document, structural, id)
                        == Some(tesseract))
            {
                named = Some((name.clone(), id));
                break;
            }
        }
        Some((tesseract, shared, named))
    } else {
        None
    };

    let companion_setup = codebook.map(|codebook| {
        let (fingerprint, shared) =
            find_shared_companion_font(incremental, structural, &codebook, font_cache);
        let mut named = None;
        for (name, font) in fonts.iter() {
            let Ok(id) = font.as_reference() else {
                continue;
            };
            if !name.starts_with(b"EVBOcr_") {
                continue;
            }
            if Some(id) == shared
                || (incremental.previous_document.has_object(id)
                    && incremental
                        .previous_document
                        .get_dictionary(id)
                        .is_ok_and(|dict| {
                            dict.get(OCR_COMPANION_FONT_KEY)
                                .and_then(Object::as_str)
                                .ok()
                                == Some(codebook.digest.as_bytes())
                        })
                    && font_cache.fingerprint(&incremental.previous_document, structural, id)
                        == Some(fingerprint))
            {
                named = Some((name.clone(), id));
                break;
            }
        }
        (codebook, fingerprint, shared, named)
    });

    if let Some(kept) = &stripped.kept_fonts {
        let kept_bmp = bmp_setup
            .as_ref()
            .and_then(|(_, _, named)| named.as_ref().map(|(name, _)| name.as_slice()));
        let kept_companion = companion_setup
            .as_ref()
            .and_then(|(_, _, _, named)| named.as_ref().map(|(name, _)| name.as_slice()));
        for removed in &stripped.removed_layer_fonts {
            if removed.starts_with(b"EVBOcr_")
                && Some(removed.as_slice()) != kept_bmp
                && Some(removed.as_slice()) != kept_companion
                && !kept.contains(removed)
            {
                fonts.remove(removed);
            }
        }
    }

    let bmp = bmp_setup.map(|(tesseract, shared, named)| {
        let (name, font) = match named {
            Some(named) => named,
            None => (
                crate::text_layer::unique_font_name(&fonts, b"f-0-0"),
                match shared {
                    Some(id) => id,
                    None => add_tesseract_font(&mut incremental.new_document),
                },
            ),
        };
        font_cache.shared_fonts.entry(tesseract).or_insert(font);
        fonts.set(name.clone(), Object::Reference(font));
        name
    });

    let companion = companion_setup.map(|(codebook, fingerprint, shared, named)| {
        let (name, font) = match named {
            Some(named) => named,
            None => (
                crate::text_layer::unique_font_name(&fonts, b"astral"),
                match shared {
                    Some(id) => id,
                    None => add_companion_font(&mut incremental.new_document, &codebook),
                },
            ),
        };
        font_cache.shared_fonts.entry(fingerprint).or_insert(font);
        fonts.set(name.clone(), Object::Reference(font));
        OcrCompanionPageFont { name, codebook }
    });

    resources.set("Font", fonts);
    incremental
        .new_document
        .get_dictionary_mut(page_id)?
        .set("Resources", resources);
    Ok(OcrPageFonts { bmp, companion })
}

fn utf16be(units: &[u16]) -> Vec<u8> {
    units.iter().flat_map(|unit| unit.to_be_bytes()).collect()
}

fn actual_text_utf16be(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.extend_from_slice(&0xFEFFu16.to_be_bytes());
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    bytes
}

/// A layer's content stream as it is drawn, encoded one operation at a time
/// so that a layer past its bounds stops before it is built whole.
#[derive(Default)]
pub(crate) struct LayerContent {
    pub(crate) bytes: Vec<u8>,
    operations: usize,
    pub(crate) uses_actual_text: bool,
}

const PDF_HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn write_pdf_u64(out: &mut Vec<u8>, mut value: u64) {
    let mut digits = [0u8; 20];
    let mut pos = digits.len();
    loop {
        pos -= 1;
        digits[pos] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[pos..]);
}

fn write_pdf_i64(out: &mut Vec<u8>, value: i64) {
    if value < 0 {
        out.push(b'-');
    }
    write_pdf_u64(out, value.unsigned_abs());
}

fn write_pdf_name(out: &mut Vec<u8>, name: &[u8]) {
    out.push(b'/');
    for &byte in name {
        if b" \t\n\r\x0C()<>[]{}/%#".contains(&byte) || !(33..=126).contains(&byte) {
            out.push(b'#');
            out.push(PDF_HEX_UPPER[usize::from(byte >> 4)]);
            out.push(PDF_HEX_UPPER[usize::from(byte & 0x0F)]);
        } else {
            out.push(byte);
        }
    }
}

fn write_content_object(out: &mut Vec<u8>, object: &Object) -> Result<()> {
    use std::io::Write as _;
    match object {
        Object::Null => out.extend_from_slice(b"null"),
        Object::Boolean(value) => out.extend_from_slice(if *value { b"true" } else { b"false" }),
        Object::Integer(value) => write_pdf_i64(out, *value),
        Object::Real(value) => {
            let start = out.len();
            write!(out, "{value}")?;
            if value.is_finite() && !out[start..].contains(&b'.') {
                out.extend_from_slice(b".0");
            }
        }
        Object::Name(name) => write_pdf_name(out, name),
        Object::String(text, StringFormat::Hexadecimal) => {
            out.reserve(text.len() * 2 + 2);
            out.push(b'<');
            for &byte in text {
                out.push(PDF_HEX_UPPER[usize::from(byte >> 4)]);
                out.push(PDF_HEX_UPPER[usize::from(byte & 0x0F)]);
            }
            out.push(b'>');
        }
        Object::Array(array) => {
            out.push(b'[');
            let mut first = true;
            for item in array {
                if first {
                    first = false;
                } else if lopdf::Writer::need_separator(item) {
                    out.push(b' ');
                }
                write_content_object(out, item)?;
            }
            out.push(b']');
        }
        Object::Dictionary(dict) => {
            out.extend_from_slice(b"<<");
            for (key, value) in dict {
                write_pdf_name(out, key);
                if lopdf::Writer::need_separator(value) {
                    out.push(b' ');
                }
                write_content_object(out, value)?;
            }
            out.extend_from_slice(b">>");
        }
        Object::String(_, StringFormat::Literal) | Object::Reference(_) | Object::Stream(_) => {
            lopdf::Writer::write_object(out, object)?;
        }
    }
    Ok(())
}

fn write_content_operation(out: &mut Vec<u8>, operation: &ContentOperation) -> Result<()> {
    if let ("BI", [Object::Stream(_)]) =
        (operation.operator.as_str(), operation.operands.as_slice())
    {
        out.extend_from_slice(
            &Content {
                operations: std::slice::from_ref(operation),
            }
            .encode()?,
        );
        return Ok(());
    }
    for operand in &operation.operands {
        write_content_object(out, operand)?;
        out.push(b' ');
    }
    out.extend_from_slice(operation.operator.as_bytes());
    Ok(())
}

impl LayerContent {
    pub(crate) fn push(&mut self, operation: ContentOperation) -> Result<()> {
        self.operations += 1;
        if !self.bytes.is_empty() {
            self.bytes.push(b'\n');
        }
        write_content_operation(&mut self.bytes, &operation)?;
        if self.operations > MAX_OCR_LAYER_OPERATIONS
            || self.bytes.len() > MAX_OCR_LAYER_CONTENT_BYTES
        {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "OCR page layer draws more than {MAX_OCR_LAYER_OPERATIONS} operations or {MAX_OCR_LAYER_CONTENT_BYTES} bytes"
                ),
            ));
        }
        Ok(())
    }
}

fn encode_companion_cids(
    codebook: &CompanionCodebook,
    characters: impl Iterator<Item = char>,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for character in characters {
        let cid = codebook
            .cid(character)
            .ok_or("OCR companion codebook is missing a word scalar")?;
        bytes.extend_from_slice(&cid.to_be_bytes());
    }
    Ok(bytes)
}

type Matrix3 = [[f64; 3]; 3];

fn multiply(left: Matrix3, right: Matrix3) -> Matrix3 {
    let mut result = [[0.0; 3]; 3];
    for (row, result_row) in result.iter_mut().enumerate() {
        for (column, value) in result_row.iter_mut().enumerate() {
            *value = (0..3).map(|k| left[row][k] * right[k][column]).sum();
        }
    }
    result
}

fn affine(matrix: [f64; 6]) -> Matrix3 {
    [
        [matrix[0], matrix[2], matrix[4]],
        [matrix[1], matrix[3], matrix[5]],
        [0.0, 0.0, 1.0],
    ]
}

/// The checks every host's instructions pass before any page is written.
fn validate_ocr_text_layer<S>(instructions: &OcrTextLayerFile<S>) -> Result<()> {
    if instructions.pages.is_empty() {
        return Err("ocr-text-layer requires at least one page".into());
    }
    let mut pages = HashSet::new();
    for page in &instructions.pages {
        if page.page_number == 0 || !pages.insert(page.page_number) {
            return Err("ocr-text-layer page numbers must be positive and unique".into());
        }
    }
    Ok(())
}

/// Maps `source` into the target page's user space, as displayed. The OCR
/// layer's source is the displayed page in points with y up from `(0, 0)`: the
/// raster was rendered from the displayed (rotated, cropped) page view, so it
/// corresponds to that view in display orientation, whatever `/UserUnit` the
/// page declares. A preprocessing inverse, in the source's units with y down,
/// maps what recognition read back to the rendered raster first.
pub(crate) fn ocr_layer_matrix(
    view: PdfRect,
    rotation: i64,
    source: PdfRect,
    inverse: Option<[f64; 6]>,
) -> Result<[f64; 6]> {
    ocr_layer_matrix_in_space(view, rotation, source, source.height(), inverse)
}

fn ocr_layer_matrix_in_space(
    view: PdfRect,
    rotation: i64,
    source: PdfRect,
    text_height: f64,
    inverse: Option<[f64; 6]>,
) -> Result<[f64; 6]> {
    let (source_width, source_height) = (source.width(), source.height());
    if !(source_width > 0.0
        && source_height > 0.0
        && text_height > 0.0
        && view.width() > 0.0
        && view.height() > 0.0)
    {
        return Err("ocr-text-layer page boxes must have positive extents".into());
    }
    let quarter_turn = rotation == 90 || rotation == 270;
    let displayed_width = if quarter_turn {
        view.height()
    } else {
        view.width()
    };
    let displayed_height = if quarter_turn {
        view.width()
    } else {
        view.height()
    };
    let x_scale = displayed_width / source_width;
    let y_scale = displayed_height / source_height;
    let page = affine(match rotation {
        90 => [0.0, x_scale, -y_scale, 0.0, view.x2, view.y1],
        180 => [-x_scale, 0.0, 0.0, -y_scale, view.x2, view.y2],
        270 => [0.0, -x_scale, y_scale, 0.0, view.x1, view.y2],
        _ => [x_scale, 0.0, 0.0, y_scale, view.x1, view.y1],
    });
    let origin = affine([1.0, 0.0, 0.0, 1.0, -source.x1, -source.y1]);
    let composed = match inverse {
        None => multiply(page, origin),
        Some(inverse) => {
            // Text space (y up, height `text_height`) -> recognized raster space (y down),
            // through the preprocessing inverse to rendered display space (y down), and
            // back up in displayed-page height (`source_height`).
            let flip_in = [[1.0, 0.0, 0.0], [0.0, -1.0, text_height], [0.0, 0.0, 1.0]];
            let flip_out = [[1.0, 0.0, 0.0], [0.0, -1.0, source_height], [0.0, 0.0, 1.0]];
            multiply(
                page,
                multiply(
                    flip_out,
                    multiply(affine(inverse), multiply(flip_in, origin)),
                ),
            )
        }
    };
    let matrix = [
        composed[0][0],
        composed[1][0],
        composed[0][1],
        composed[1][1],
        composed[0][2],
        composed[1][2],
    ];
    if !matrix.iter().all(|value| value.is_finite())
        || (matrix[0] * matrix[3] - matrix[1] * matrix[2]).abs() <= f64::EPSILON
    {
        return Err("ocr-text-layer page mapping is not invertible".into());
    }
    Ok(matrix)
}

enum OcrLayerFontDecoder {
    Utf16Be,
    Companion(HashMap<u16, char>),
    InvalidCompanion,
}

fn hex_token_bytes(token: &str) -> Option<Vec<u8>> {
    let value = token.strip_prefix('<')?.strip_suffix('>')?;
    if value.is_empty()
        || !value.len().is_multiple_of(2)
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect()
}

fn scalar_from_cmap_utf16be(bytes: &[u8]) -> Option<char> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect::<Vec<_>>();
    let mut characters = char::decode_utf16(units);
    let character = characters.next()?.ok()?;
    characters.next().is_none().then_some(character)
}

fn is_identity_bfrange_cmap(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    if text.contains("beginbfchar") {
        return false;
    }
    let mut in_range = false;
    let mut saw_identity = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.ends_with("beginbfrange") {
            in_range = true;
            continue;
        }
        if trimmed == "endbfrange" {
            in_range = false;
            continue;
        }
        if in_range && !trimmed.is_empty() {
            let tokens = trimmed.split_ascii_whitespace().collect::<Vec<_>>();
            if tokens.len() == 3
                && tokens[0].eq_ignore_ascii_case("<0000>")
                && tokens[1].eq_ignore_ascii_case("<FFFF>")
                && tokens[2].eq_ignore_ascii_case("<0000>")
            {
                saw_identity = true;
            } else {
                return false;
            }
        }
    }
    saw_identity && !in_range
}

fn parse_companion_to_unicode(bytes: &[u8]) -> Option<HashMap<u16, char>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut map = HashMap::new();
    let mut in_bfchar = false;
    let mut expected_count = None;
    let mut block_count = 0usize;
    let mut saw_bfchar = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains("beginbfrange") {
            return None;
        }
        if trimmed.ends_with("beginbfchar") {
            if in_bfchar {
                return None;
            }
            let tokens = trimmed.split_ascii_whitespace().collect::<Vec<_>>();
            expected_count = match tokens.as_slice() {
                [count, "beginbfchar"] => Some(count.parse::<usize>().ok()?),
                ["beginbfchar"] => None,
                _ => return None,
            };
            in_bfchar = true;
            saw_bfchar = true;
            block_count = 0;
            continue;
        }
        if trimmed == "endbfchar" {
            if !in_bfchar || expected_count.is_some_and(|expected| expected != block_count) {
                return None;
            }
            in_bfchar = false;
            expected_count = None;
            continue;
        }
        if in_bfchar {
            let tokens = trimmed.split_ascii_whitespace().collect::<Vec<_>>();
            if tokens.len() != 2 {
                return None;
            }
            let code_bytes = hex_token_bytes(tokens[0])?;
            let [high, low] = code_bytes.as_slice() else {
                return None;
            };
            let cid = u16::from_be_bytes([*high, *low]);
            let character = scalar_from_cmap_utf16be(&hex_token_bytes(tokens[1])?)?;
            map.insert(cid, character);
            block_count += 1;
        }
    }
    if in_bfchar || !saw_bfchar || map.is_empty() {
        return None;
    }
    Some(map)
}

struct OcrPageFontDecoders<'a> {
    source: Option<(&'a IncrementalDocument, Option<StructuralSource<'a>>)>,
    page_fonts: BTreeMap<Vec<u8>, Object>,
    decoders: HashMap<Vec<u8>, OcrLayerFontDecoder>,
}

impl<'a> OcrPageFontDecoders<'a> {
    #[cfg(test)]
    fn utf16_only() -> Self {
        Self {
            source: None,
            page_fonts: BTreeMap::new(),
            decoders: HashMap::new(),
        }
    }

    fn get(&mut self, font_name: &[u8]) -> &OcrLayerFontDecoder {
        if !self.decoders.contains_key(font_name) {
            let decoder = match self.source {
                Some((incremental, structural)) => resolve_ocr_layer_font_decoder(
                    incremental,
                    structural,
                    &self.page_fonts,
                    font_name,
                ),
                None => OcrLayerFontDecoder::Utf16Be,
            };
            self.decoders.insert(font_name.to_vec(), decoder);
        }
        &self.decoders[font_name]
    }
}

fn resolve_ocr_layer_font_decoder(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_fonts: &BTreeMap<Vec<u8>, Object>,
    font_name: &[u8],
) -> OcrLayerFontDecoder {
    let Some(font_object) = page_fonts.get(font_name) else {
        return OcrLayerFontDecoder::Utf16Be;
    };
    let document = &incremental.previous_document;
    let Some(font_dict) = document
        .resolved(font_object)
        .ok()
        .and_then(|object| object.as_dict().ok())
    else {
        return if font_name.starts_with(b"EVBOcr_astral") {
            OcrLayerFontDecoder::InvalidCompanion
        } else {
            OcrLayerFontDecoder::Utf16Be
        };
    };
    let marked_companion = font_dict.has(OCR_COMPANION_FONT_KEY);
    let to_unicode = match font_dict.get(b"ToUnicode") {
        Ok(object) => object,
        Err(_) => {
            return if marked_companion {
                OcrLayerFontDecoder::InvalidCompanion
            } else {
                OcrLayerFontDecoder::Utf16Be
            };
        }
    };
    let bytes = match to_unicode {
        Object::Reference(id) => incremental
            .read_base_stream_bounded(structural, *id, MAX_COMPANION_TO_UNICODE_BYTES)
            .ok()
            .flatten(),
        Object::Stream(stream) => {
            crate::plain_stream_with_limit(stream, MAX_COMPANION_TO_UNICODE_BYTES).ok()
        }
        _ => None,
    };
    let Some(bytes) = bytes else {
        return OcrLayerFontDecoder::InvalidCompanion;
    };
    if !marked_companion && is_identity_bfrange_cmap(&bytes) {
        return OcrLayerFontDecoder::Utf16Be;
    }
    match parse_companion_to_unicode(&bytes) {
        Some(map) => OcrLayerFontDecoder::Companion(map),
        None => OcrLayerFontDecoder::InvalidCompanion,
    }
}

fn has_legacy_actual_text(
    operations: &[ContentOperation],
    decoders: &mut OcrPageFontDecoders<'_>,
) -> bool {
    enum MarkedSpan {
        Other,
        CompanionWord {
            saw_show: bool,
            valid_companion: bool,
        },
    }
    let mut current_font: Option<&[u8]> = None;
    let mut spans: Vec<MarkedSpan> = Vec::new();
    for operation in operations {
        match operation.operator.as_str() {
            "Tf" => {
                if let Some(name) = operation.operands.first().and_then(|o| o.as_name().ok()) {
                    current_font = Some(name);
                }
            }
            "BMC" => spans.push(MarkedSpan::Other),
            "BDC" => {
                let has_actual_text = operation.operands.get(1).is_some_and(|properties| {
                    properties
                        .as_dict()
                        .is_ok_and(|dict| dict.has(b"ActualText"))
                });
                if !has_actual_text {
                    spans.push(MarkedSpan::Other);
                    continue;
                }
                let is_evb_word_span = operation
                    .operands
                    .first()
                    .and_then(|tag| tag.as_name().ok())
                    == Some(b"Span".as_slice())
                    && operation.operands.get(1).is_some_and(|properties| {
                        properties.as_dict().is_ok_and(|dict| {
                            dict.get(OCR_WORD_SPAN_PROPERTY)
                                .and_then(Object::as_bool)
                                .ok()
                                == Some(true)
                        })
                    })
                    && !spans
                        .iter()
                        .any(|span| matches!(span, MarkedSpan::CompanionWord { .. }));
                if !is_evb_word_span {
                    return true;
                }
                spans.push(MarkedSpan::CompanionWord {
                    saw_show: false,
                    valid_companion: true,
                });
            }
            "EMC" => {
                if let Some(MarkedSpan::CompanionWord {
                    saw_show,
                    valid_companion,
                }) = spans.pop()
                {
                    if !saw_show || !valid_companion {
                        return true;
                    }
                }
            }
            "Tj" | "TJ" | "'" | "\"" => {
                if let Some(MarkedSpan::CompanionWord {
                    saw_show,
                    valid_companion,
                }) = spans.last_mut()
                {
                    *saw_show = true;
                    let is_companion = current_font.is_some_and(|font| {
                        matches!(decoders.get(font), OcrLayerFontDecoder::Companion(_))
                    });
                    if !is_companion {
                        *valid_companion = false;
                    }
                }
            }
            _ => {}
        }
    }
    spans
        .iter()
        .any(|span| matches!(span, MarkedSpan::CompanionWord { .. }))
}

enum EvbOcrLayerRead {
    Lines(Vec<OcrLayerLine>),
    Empty,
    Uncertain,
}

/// How far, in default user space units, a covering image or Form BBox may
/// fall short of the page's edge: scans are placed at whole points, boxes need not be.
const PAGE_COVER_TOLERANCE: f64 = 1.0;

pub(crate) fn is_finite_pdf_matrix(matrix: &crate::split_pages::PdfMatrix) -> bool {
    [matrix.a, matrix.b, matrix.c, matrix.d, matrix.e, matrix.f]
        .iter()
        .all(|value| value.is_finite())
}

pub(crate) fn resolve_object_with_id<'a>(
    document: &'a Document,
    object: &'a Object,
) -> Option<(Option<ObjectId>, &'a Object)> {
    let mut current = object;
    let mut last_id = None;
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(id) = current.as_reference() else {
            return Some((last_id, current));
        };
        last_id = Some(id);
        current = document.stored_object(id)?;
    }
    None
}

fn resolve_finite_numbers<const N: usize>(
    document: &Document,
    object: &Object,
) -> Option<[f64; N]> {
    let values = document.resolved(object).ok()?.as_array().ok()?;
    if values.len() != N {
        return None;
    }
    let mut out = [0.0; N];
    for (slot, item) in out.iter_mut().zip(values.iter()) {
        let resolved = document.resolved(item).ok()?;
        let value = object_to_f64(resolved).ok()?;
        if !value.is_finite() {
            return None;
        }
        *slot = value;
    }
    Some(out)
}

fn rect_covers_visible(
    ctm: crate::split_pages::PdfMatrix,
    rect: PdfRect,
    visible: PdfRect,
) -> bool {
    if !is_finite_pdf_matrix(&ctm) {
        return false;
    }
    let det = ctm.a * ctm.d - ctm.b * ctm.c;
    if !det.is_finite() || det.abs() <= 1e-12 {
        return false;
    }
    let (rx1, rx2) = (rect.x1.min(rect.x2), rect.x1.max(rect.x2));
    let (ry1, ry2) = (rect.y1.min(rect.y2), rect.y1.max(rect.y2));
    let (vx1, vx2) = (visible.x1.min(visible.x2), visible.x1.max(visible.x2));
    let (vy1, vy2) = (visible.y1.min(visible.y2), visible.y1.max(visible.y2));
    if ![rx1, rx2, ry1, ry2, vx1, vx2, vy1, vy2]
        .iter()
        .all(|value| value.is_finite())
        || rx2 <= rx1
        || ry2 <= ry1
        || vx2 <= vx1
        || vy2 <= vy1
    {
        return false;
    }
    let mid_x = (vx1 + vx2) * 0.5;
    let mid_y = (vy1 + vy2) * 0.5;
    let tx1 = (vx1 + PAGE_COVER_TOLERANCE).min(mid_x);
    let tx2 = (vx2 - PAGE_COVER_TOLERANCE).max(mid_x);
    let ty1 = (vy1 + PAGE_COVER_TOLERANCE).min(mid_y);
    let ty2 = (vy2 - PAGE_COVER_TOLERANCE).max(mid_y);
    let eps_x = (rx2 - rx1) * 1e-9;
    let eps_y = (ry2 - ry1) * 1e-9;
    [(tx1, ty1), (tx2, ty1), (tx1, ty2), (tx2, ty2)]
        .into_iter()
        .all(|(px, py)| {
            let dx = px - ctm.e;
            let dy = py - ctm.f;
            let x = (ctm.d * dx - ctm.c * dy) / det;
            let y = (-ctm.b * dx + ctm.a * dy) / det;
            x.is_finite()
                && y.is_finite()
                && x >= rx1 - eps_x
                && x <= rx2 + eps_x
                && y >= ry1 - eps_y
                && y <= ry2 + eps_y
        })
}

fn is_inert_cover_form_operator(operator: &str) -> bool {
    matches!(
        operator,
        "MP" | "DP"
            | "BX"
            | "EX"
            | "w"
            | "J"
            | "j"
            | "M"
            | "d"
            | "ri"
            | "i"
            | "CS"
            | "cs"
            | "SC"
            | "SCN"
            | "sc"
            | "scn"
            | "G"
            | "g"
            | "RG"
            | "rg"
            | "K"
            | "k"
    )
}

/// The lines of an inline EVB OCR layer in content order. The writer draws one
/// text object per block and starts each later line with `T*`; layers earlier
/// versions copied from Tesseract's page PDFs step `Td` down each line
/// instead. Poppler layout breaks skewed baselines, so recognition order is
/// read from the layer itself, and where each line stands from its `Tm` and
/// `Td` positions. Right-to-left words and older layers use a `Tm` per glyph
/// and are read by the same positioning state. Companion astral fonts decode
/// big-endian CIDs through their `/ToUnicode` table; a malformed map or
/// unknown CID yields an uncertain result instead of literal CIDs. A layer
/// drawn as a Form XObject by earlier versions has no inline text. Saved PDFs
/// keep every one of these layers, so this reader keeps reading all of them.
#[derive(Clone, Copy)]
struct ActiveBlockMetadata {
    role: OcrBlockRole,
    heading_level: Option<u8>,
    table_cell: Option<OcrTableCellLocation>,
}

fn parse_ocr_block_metadata(dict: &Dictionary) -> Option<ActiveBlockMetadata> {
    let role = dict
        .get(b"Role")
        .ok()
        .and_then(|object| object.as_name().ok())
        .and_then(OcrBlockRole::from_pdf_name)?;
    let heading_level = if role == OcrBlockRole::Heading {
        dict.get(b"Level")
            .ok()
            .and_then(|object| object.as_i64().ok())
            .and_then(|level| u8::try_from(level).ok())
            .filter(|level| (1..=3).contains(level))
    } else {
        None
    };
    let table_cell = if role == OcrBlockRole::Table {
        let int_u32 = |key: &[u8]| {
            dict.get(key)
                .ok()
                .and_then(|object| object.as_i64().ok())
                .and_then(|value| u32::try_from(value).ok())
        };
        match (int_u32(b"TableId"), int_u32(b"Row"), int_u32(b"Col")) {
            (Some(table_id), Some(row), Some(col)) => {
                let candidate = OcrTableCellLocation {
                    table_id,
                    row,
                    col,
                    row_span: int_u32(b"RowSpan"),
                    col_span: int_u32(b"ColSpan"),
                };
                candidate.is_valid().then_some(candidate)
            }
            _ => None,
        }
    } else {
        None
    };
    Some(ActiveBlockMetadata {
        role,
        heading_level,
        table_cell,
    })
}

fn evb_ocr_layer_lines_from_operations(
    operations: &[ContentOperation],
    decoders: &mut OcrPageFontDecoders<'_>,
) -> EvbOcrLayerRead {
    let mut lines: Vec<OcrLayerLine> = Vec::new();
    let mut line: Option<OcrLayerLine> = None;
    let mut block = 0u32;
    let mut blocks_seen = 0u32;
    let mut font_size = 1.0f64;
    let mut current_font: Option<&[u8]> = None;
    let mut matrix = crate::split_pages::PdfMatrix::IDENTITY;
    // Origin and scale of the next word or legacy glyph.
    let mut origin = (0.0f64, 0.0f64, 1.0f64);
    let mut marked_blocks: Vec<Option<ActiveBlockMetadata>> = Vec::new();
    let mut pending_paragraph_break = false;
    let break_line = |line: &mut Option<OcrLayerLine>, lines: &mut Vec<OcrLayerLine>| {
        if let Some(mut done) = line.take() {
            done.text.truncate(done.text.trim_end().len());
            if !done.text.is_empty() {
                lines.push(done);
            }
        }
    };
    // Tesseract shows Unicode through Identity-H, so every string is UTF-16BE.
    let decode_utf16 = |bytes: &[u8]| -> String {
        char::decode_utf16(
            bytes
                .chunks_exact(2)
                .map(|unit| u16::from_be_bytes([unit[0], unit[1]])),
        )
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
    };
    let round = |value: f64| (value * 10.0).round() / 10.0;
    for operation in operations {
        let number = |index: usize| {
            operation
                .operands
                .get(index)
                .and_then(|operand| operand.as_float().ok())
                .map(f64::from)
        };
        let active_meta = marked_blocks.iter().rev().find_map(|entry| *entry);
        let mut show = |object: &Object,
                        line: &mut Option<OcrLayerLine>,
                        block: u32,
                        origin: (f64, f64, f64),
                        font_size: f64,
                        pending_paragraph_break: &mut bool|
         -> Option<()> {
            let decoder = match current_font {
                Some(font_name) => decoders.get(font_name),
                None => &OcrLayerFontDecoder::Utf16Be,
            };
            let mut text = String::new();
            for item in object
                .as_array()
                .map_or(std::slice::from_ref(object), Vec::as_slice)
            {
                if let Object::String(bytes, _) = item {
                    match decoder {
                        OcrLayerFontDecoder::Utf16Be => text.push_str(&decode_utf16(bytes)),
                        OcrLayerFontDecoder::Companion(map) => {
                            if !bytes.len().is_multiple_of(2) {
                                return None;
                            }
                            for pair in bytes.chunks_exact(2) {
                                let cid = u16::from_be_bytes([pair[0], pair[1]]);
                                text.push(*map.get(&cid)?);
                            }
                        }
                        OcrLayerFontDecoder::InvalidCompanion => return None,
                    }
                }
            }
            if text.is_empty() {
                return Some(());
            }
            let current = line.get_or_insert_with(|| {
                let paragraph_break = std::mem::take(pending_paragraph_break).then_some(true);
                OcrLayerLine {
                    block,
                    text: String::new(),
                    left: round(origin.0),
                    right: round(origin.0),
                    baseline: round(origin.1),
                    size: round(font_size * origin.2),
                    role: active_meta.map(|meta| meta.role),
                    heading_level: active_meta.and_then(|meta| meta.heading_level),
                    paragraph_break,
                    table_cell: active_meta.and_then(|meta| meta.table_cell),
                }
            });
            current.text.push_str(&text);
            current.right = round(origin.0);
            Some(())
        };
        match operation.operator.as_str() {
            "BMC" => marked_blocks.push(None),
            "BDC" => {
                let meta = if operation
                    .operands
                    .first()
                    .and_then(|tag| tag.as_name().ok())
                    == Some(OCR_BLOCK_MARKED_TAG)
                {
                    operation
                        .operands
                        .get(1)
                        .and_then(|props| props.as_dict().ok())
                        .and_then(parse_ocr_block_metadata)
                } else {
                    None
                };
                marked_blocks.push(meta);
            }
            "EMC" => {
                marked_blocks.pop();
            }
            "MP" => {
                if operation
                    .operands
                    .first()
                    .and_then(|tag| tag.as_name().ok())
                    == Some(OCR_PARAGRAPH_BREAK_TAG)
                {
                    pending_paragraph_break = true;
                }
            }
            // Tesseract's text objects and vertical line steps separate lines.
            "BT" => {
                break_line(&mut line, &mut lines);
                pending_paragraph_break = false;
                block = blocks_seen;
                blocks_seen += 1;
            }
            "T*" => break_line(&mut line, &mut lines),
            "Tf" => {
                if let Some(name) = operation.operands.first().and_then(|o| o.as_name().ok()) {
                    current_font = Some(name);
                }
                if let Some(size) = number(1) {
                    font_size = size.abs().max(f64::EPSILON);
                }
            }
            "Tm" => {
                if let Some(next) = crate::split_pages::PdfMatrix::from_operation(operation) {
                    matrix = next;
                    origin = (matrix.e, matrix.f, matrix.c.hypot(matrix.d));
                }
            }
            "Td" | "TD" => {
                if let (Some(x), Some(y)) = (number(0), number(1)) {
                    if y.abs() > font_size * 0.5 {
                        break_line(&mut line, &mut lines);
                    }
                    matrix = matrix.concat(crate::split_pages::PdfMatrix::translation(x, y));
                    origin = (matrix.e, matrix.f, matrix.c.hypot(matrix.d));
                }
            }
            "Tj" | "TJ" => {
                if let Some(text) = operation.operands.first() {
                    if show(
                        text,
                        &mut line,
                        block,
                        origin,
                        font_size,
                        &mut pending_paragraph_break,
                    )
                    .is_none()
                    {
                        return EvbOcrLayerRead::Uncertain;
                    }
                }
            }
            "'" | "\"" => {
                break_line(&mut line, &mut lines);
                if let Some(text) = operation.operands.last() {
                    if show(
                        text,
                        &mut line,
                        block,
                        origin,
                        font_size,
                        &mut pending_paragraph_break,
                    )
                    .is_none()
                    {
                        return EvbOcrLayerRead::Uncertain;
                    }
                }
            }
            _ => {}
        }
    }
    break_line(&mut line, &mut lines);
    if lines.is_empty() {
        EvbOcrLayerRead::Empty
    } else {
        EvbOcrLayerRead::Lines(lines)
    }
}

#[cfg(test)]
fn evb_ocr_layer_lines(bytes: &[u8]) -> Option<Vec<OcrLayerLine>> {
    let content = parse_content(bytes).ok()?.ok()?;
    let mut decoders = OcrPageFontDecoders::utf16_only();
    match evb_ocr_layer_lines_from_operations(&content.operations, &mut decoders) {
        EvbOcrLayerRead::Lines(lines) => Some(lines),
        EvbOcrLayerRead::Empty | EvbOcrLayerRead::Uncertain => None,
    }
}

/// Seeds `font_cache.shared_fonts` with a Tesseract glyphless font the
/// document already holds, so a later revision reuses that object whichever
/// pages it writes and in whatever order. Companion fonts are excluded so they
/// cannot consume the legacy candidate budget or prevent BMP seeding.
fn seed_ocr_font_cache(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    font_cache: &mut OcrFontCache,
) {
    let tesseract = font_cache.tesseract_fingerprint();
    if font_cache.bmp_seeded || font_cache.shared_fonts.contains_key(&tesseract) {
        font_cache.bmp_seeded = true;
        return;
    }
    font_cache.bmp_seeded = true;
    let candidates = incremental
        .previous_document
        .objects
        .iter()
        .filter(|(_, object)| {
            object.as_dict().is_ok_and(|dict| {
                font_dict_name(dict, b"Subtype") == Some(b"Type0".as_slice())
                    && font_dict_name(dict, b"BaseFont") == Some(b"GlyphLessFont".as_slice())
                    && !dict.has(OCR_COMPANION_FONT_KEY)
            })
        })
        .map(|(id, _)| *id)
        .take(MAX_SHARED_FONT_CANDIDATES)
        .collect::<Vec<_>>();
    for id in candidates {
        if font_cache.fingerprint(&incremental.previous_document, structural, id) == Some(tesseract)
        {
            font_cache.shared_fonts.insert(tesseract, id);
            return;
        }
    }
}

fn parse_pdf_version(raw: &str) -> Option<(u32, u32)> {
    let (major, minor) = raw.trim().split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

fn effective_pdf_version(incremental: &IncrementalDocument) -> Option<(u32, u32)> {
    let previous = incremental.get_prev_documents();
    let header = parse_pdf_version(&previous.version);
    let catalog = previous
        .root_id()
        .ok()
        .and_then(|catalog_id| {
            incremental
                .new_document
                .get_dictionary(catalog_id)
                .ok()
                .or_else(|| previous.get_dictionary(catalog_id).ok())
        })
        .and_then(|dict| dict.get(b"Version").ok())
        .and_then(|object| object.as_name().ok())
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(parse_pdf_version);
    match (header, catalog) {
        (Some(header), Some(catalog)) => Some(header.max(catalog)),
        (Some(header), None) => Some(header),
        (None, Some(catalog)) => Some(catalog),
        (None, None) => None,
    }
}

fn ensure_pdf_15_catalog_version_for_actual_text(
    incremental: &mut IncrementalDocument,
) -> Result<()> {
    if effective_pdf_version(incremental).is_some_and(|version| version >= (1, 5)) {
        return Ok(());
    }
    let catalog_id = incremental.get_prev_documents().root_id()?;
    incremental.opt_clone_object_to_new_document(catalog_id)?;
    incremental
        .new_document
        .get_dictionary_mut(catalog_id)?
        .set("Version", Object::Name(b"1.5".to_vec()));
    Ok(())
}

/// Maximum PDF byte size scanned linearly for pre-existing `GlyphLessFont`
/// objects before falling back to `SourcePdf::open_append_base`, which skips
/// binary image stream bodies via `/Length`.
const MAX_SPARSE_OCR_RAW_SCAN_BYTES: u64 = 32 * 1024 * 1024;
const SPARSE_OCR_SCAN_CHUNK_BYTES: usize = 256 * 1024;
const SPARSE_OCR_SCAN_OVERLAP_BYTES: usize = 16 * 1024;
const MAX_SPARSE_OCR_FONT_CANDIDATES: usize = 256;

fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, 0x00 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

fn is_pdf_ws_or_delim(byte: u8) -> bool {
    is_pdf_whitespace(byte)
        || matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Returns true if the PDF name token containing a `#XX` hex escape at
/// `hash_pos` decodes to one of the names that affect shared OCR font
/// discovery or object-stream detection.
fn hex_escaped_name_matches_ocr_keyword(buf: &[u8], hash_pos: usize) -> bool {
    let mut name_start = None;
    let mut pos = hash_pos;
    while pos > 0 && hash_pos - pos <= 64 {
        let prev = buf[pos - 1];
        if prev == b'/' {
            name_start = Some(pos);
            break;
        }
        if is_pdf_ws_or_delim(prev) {
            return false;
        }
        pos -= 1;
    }
    let Some(mut cursor) = name_start else {
        return false;
    };
    let mut decoded = [0u8; 64];
    let mut len = 0usize;
    while cursor < buf.len() && !is_pdf_ws_or_delim(buf[cursor]) {
        if len >= decoded.len() {
            return false;
        }
        if buf[cursor] == b'#' && cursor + 2 < buf.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(buf[cursor + 1]), hex_nibble(buf[cursor + 2]))
            {
                decoded[len] = (hi << 4) | lo;
                len += 1;
                cursor += 3;
                continue;
            }
        }
        decoded[len] = buf[cursor];
        len += 1;
        cursor += 1;
    }
    matches!(
        &decoded[..len],
        b"ObjStm" | b"GlyphLessFont" | b"BaseFont" | b"Type"
    )
}

fn parse_obj_header_before(prefix: &[u8], obj_pos: usize, window_start: u64) -> Option<ObjectId> {
    let mut cursor = obj_pos;
    while cursor > 0 && is_pdf_whitespace(prefix[cursor - 1]) {
        cursor -= 1;
    }
    if cursor == obj_pos {
        return None;
    }
    let gen_end = cursor;
    while cursor > 0 && prefix[cursor - 1].is_ascii_digit() {
        cursor -= 1;
    }
    if cursor == gen_end {
        return None;
    }
    let generation = std::str::from_utf8(&prefix[cursor..gen_end])
        .ok()?
        .parse::<u16>()
        .ok()?;
    let ws_before_gen_end = cursor;
    while cursor > 0 && is_pdf_whitespace(prefix[cursor - 1]) {
        cursor -= 1;
    }
    if cursor == ws_before_gen_end {
        return None;
    }
    let num_end = cursor;
    while cursor > 0 && prefix[cursor - 1].is_ascii_digit() {
        cursor -= 1;
    }
    if cursor == num_end {
        return None;
    }
    if cursor > 0 {
        if !is_pdf_ws_or_delim(prefix[cursor - 1]) {
            return None;
        }
    } else if window_start != 0 {
        return None;
    }
    let number = std::str::from_utf8(&prefix[cursor..num_end])
        .ok()?
        .parse::<u32>()
        .ok()?;
    (number > 0).then_some((number, generation))
}

fn find_enclosing_indirect_object_id(prefix: &[u8], window_start: u64) -> Option<ObjectId> {
    if prefix.len() < 3 {
        return None;
    }
    let mut found = None;
    let mut pos = prefix.len() - 3;
    loop {
        if prefix[pos..].starts_with(b"endobj")
            && (pos == 0 || is_pdf_ws_or_delim(prefix[pos - 1]))
            && (pos + 6 == prefix.len() || is_pdf_ws_or_delim(prefix[pos + 6]))
        {
            return found;
        }
        if prefix[pos..].starts_with(b"%%EOF")
            && (pos == 0 || prefix[pos - 1] == b'\n' || prefix[pos - 1] == b'\r')
        {
            return found;
        }
        if prefix[pos..].starts_with(b"obj")
            && (pos + 3 == prefix.len() || is_pdf_ws_or_delim(prefix[pos + 3]))
        {
            if let Some(id) = parse_obj_header_before(prefix, pos, window_start) {
                if found.is_some() {
                    // Multiple `N G obj` headers before the preceding object/EOF boundary
                    // (for example inside a string or comment); fall back to full load.
                    return None;
                }
                found = Some(id);
            }
        }
        if pos == 0 {
            return (window_start == 0).then_some(found).flatten();
        }
        pos -= 1;
    }
}

/// Streams raw PDF bytes in fixed chunks to locate candidate indirect object
/// IDs that may hold pre-existing `GlyphLessFont` Type0 dictionaries for font
/// deduplication. Returns `None` when the file may hide fonts in compressed
/// object streams, uses hex-escaped font keywords, or has ambiguous framing,
/// signaling the caller to fall back to `SourcePdf::open_append_base`.
fn scan_raw_pdf_for_ocr_fonts<S: ByteSource>(source: &S, len: u64) -> Option<BTreeSet<ObjectId>> {
    let mut candidates = BTreeSet::new();
    let mut buf = Vec::with_capacity(SPARSE_OCR_SCAN_OVERLAP_BYTES + SPARSE_OCR_SCAN_CHUNK_BYTES);
    let mut window_start = 0u64;
    let mut offset = 0u64;
    while offset < len {
        let to_read = (len - offset).min(SPARSE_OCR_SCAN_CHUNK_BYTES as u64) as usize;
        let prev_len = buf.len();
        buf.resize(prev_len + to_read, 0);
        source.read_at(offset, &mut buf[prev_len..]).ok()?;
        offset += to_read as u64;

        let search_start = prev_len.saturating_sub(64);
        let mut cursor = search_start;
        while cursor < buf.len() {
            match buf[cursor] {
                b'/' if buf[cursor..].starts_with(b"/ObjStm") => return None,
                b'G' if buf[cursor..].starts_with(b"GlyphLessFont") => {
                    let id = find_enclosing_indirect_object_id(&buf[..cursor], window_start)?;
                    candidates.insert(id);
                    if candidates.len() > MAX_SPARSE_OCR_FONT_CANDIDATES {
                        return None;
                    }
                    cursor += b"GlyphLessFont".len();
                    continue;
                }
                b'#' if cursor + 2 < buf.len()
                    && buf[cursor + 1].is_ascii_hexdigit()
                    && buf[cursor + 2].is_ascii_hexdigit() =>
                {
                    if hex_escaped_name_matches_ocr_keyword(&buf, cursor) {
                        return None;
                    }
                }
                _ => {}
            }
            cursor += 1;
        }

        if offset < len {
            let keep = buf.len().min(SPARSE_OCR_SCAN_OVERLAP_BYTES);
            let drop_len = buf.len() - keep;
            buf.drain(..drop_len);
            window_start += drop_len as u64;
        }
    }
    Some(candidates)
}

enum OcrPageLookup {
    Full(PageTreeResolver),
    Sparse(HashMap<u32, ObjectId>),
}

impl OcrPageLookup {
    fn page_id(&self, document: &Document, page_number: u32) -> Result<ObjectId> {
        match self {
            Self::Full(resolver) => resolver.page_id(document, page_number),
            Self::Sparse(pages) => pages.get(&page_number).copied().ok_or_else(|| {
                format!("Page {page_number} is outside the document page range").into()
            }),
        }
    }
}

/// Opens the append base for `ocr-text-layer`, loading only the requested page
/// branches, their `/Contents`/`/Resources`/inherited geometry, their `/Annots`
/// array container (not individual annotation dictionaries), and any
/// pre-existing `GlyphLessFont` subgraphs needed for shared-font deduplication.
/// Falls back to full `SourcePdf::open_append_base` on large files (>32 MiB,
/// where full indexed open already skips binary stream bodies via `/Length`),
/// object streams, encrypted PDFs, or any structural ambiguity.
fn open_ocr_append_base<S: ByteSource>(
    source: S,
    len: u64,
    page_numbers: &[u32],
) -> Result<(SourcePdf<S>, IncrementalDocument, u32, OcrPageLookup)> {
    let sparse = if len <= MAX_SPARSE_OCR_RAW_SCAN_BYTES {
        let cached = crate::pdf_source::RangeCacheSource::new(&source);
        match crate::pdf_source::open_append_base_index(&cached, len) {
            Ok((reader, index)) => {
                let mut target = crate::pdf_source::TargetedLoader::new(&reader, &index);
                if target.document.is_encrypted() {
                    None
                } else {
                    target.load_trailer_id();
                    match resolve_sparse_requested_pages(&mut target, page_numbers) {
                        SparsePageResolution::Resolved { page_count, pages } => {
                            let mut loaded_pages = HashSet::with_capacity(pages.len());
                            let mut page_map = HashMap::with_capacity(pages.len());
                            let mut load_ok = true;
                            for (page_number, page_id, ancestors) in pages {
                                if loaded_pages.insert(page_id)
                                    && (load_page_visibility_objects(
                                        &mut target,
                                        page_id,
                                        &ancestors,
                                    )
                                    .is_err()
                                        || load_page_annots_array_only(&mut target, page_id)
                                            .is_err())
                                {
                                    load_ok = false;
                                    break;
                                }
                                page_map.insert(page_number, page_id);
                            }
                            if load_ok {
                                if let Some(font_candidates) =
                                    scan_raw_pdf_for_ocr_fonts(&source, len)
                                {
                                    for id in font_candidates {
                                        if !crate::pdf_source::index_has_object(target.index, id) {
                                            continue;
                                        }
                                        if target.ensure_object(id).is_err() {
                                            load_ok = false;
                                            break;
                                        }
                                        let is_ocr_font = target
                                            .document
                                            .objects
                                            .get(&id)
                                            .and_then(|obj| obj.as_dict().ok())
                                            .is_some_and(|dict| {
                                                font_dict_name(dict, b"Subtype")
                                                    == Some(b"Type0".as_slice())
                                                    && font_dict_name(dict, b"BaseFont")
                                                        == Some(b"GlyphLessFont".as_slice())
                                            });
                                        if is_ocr_font
                                            && target
                                                .load_subgraph_stopping_at_pages(vec![id])
                                                .is_err()
                                        {
                                            load_ok = false;
                                            break;
                                        }
                                    }
                                    load_ok.then(|| (target.into_parts(), page_count, page_map))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        SparsePageResolution::OutOfRange(_, _)
                        | SparsePageResolution::FallbackFull => None,
                    }
                }
            }
            Err(_) => None,
        }
    } else {
        None
    };

    if let Some((parts, page_count, page_map)) = sparse {
        let mut pdf = SourcePdf::from_targeted_parts_pub(parts, source, len);
        let incremental = pdf.take_append_base_unchecked()?;
        return Ok((
            pdf,
            incremental,
            page_count,
            OcrPageLookup::Sparse(page_map),
        ));
    }

    let mut source = SourcePdf::open_append_base(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let incremental = source.take_append_base()?;
    let page_count = u32::try_from(incremental.previous_document.get_pages().len())
        .map_err(|_| "PDF page count exceeds the response range")?;
    let resolver = PageTreeResolver::new(&incremental.previous_document)?;
    Ok((
        source,
        incremental,
        page_count,
        OcrPageLookup::Full(resolver),
    ))
}

/// Writes every instruction's page into the incremental revision using a
/// pre-built `OcrPageLookup`. `load_layer` returns the structured layer an
/// instruction names, by path or by index, validated. A layer without words is
/// not a reading of the page: the page keeps whatever text it has.
fn apply_ocr_text_layer_with_lookup<S>(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_lookup: &OcrPageLookup,
    pages: &[OcrTextLayerPage<S>],
    font_cache: &mut OcrFontCache,
    strip_mode: StripHiddenText,
    mut load_layer: impl FnMut(&S) -> Result<OcrStructuredPageLayer>,
) -> Result<()> {
    assert_plaintext_base(
        incremental.get_prev_documents(),
        "Encrypted PDFs are not supported by native page ops",
    )?;
    for page in pages {
        let layer = load_layer(&page.source)?;
        let page_id = page_lookup.page_id(&incremental.previous_document, page.page_number)?;
        if !layer.has_words() {
            continue;
        }
        let view = resolve_page_view(&incremental.previous_document, page_id)?;
        let rotation = resolve_page_rotation(&incremental.previous_document, page_id)?;
        // The layer draws in the displayed page's points, as Tesseract's own
        // page PDFs did, so its `cm` only turns, offsets and unwarps: PDF.js
        // measures a combining mark's advance without the `cm`'s scale.
        let (displayed_width, displayed_height) = if rotation == 90 || rotation == 270 {
            (view.height(), view.width())
        } else {
            (view.width(), view.height())
        };
        let rendered_width_px = layer.rendered_width_px.unwrap_or(layer.raster_width_px);
        let rendered_height_px = layer.rendered_height_px.unwrap_or(layer.raster_height_px);
        let rendered_scale = (
            displayed_width / rendered_width_px,
            displayed_height / rendered_height_px,
        );
        let scale = match (layer.rendered_width_px, layer.preprocess_inverse) {
            (Some(_), Some([a, b, c, d, _, _])) => (
                (a * rendered_scale.0).hypot(b * rendered_scale.1).max(1e-9),
                (c * rendered_scale.0).hypot(d * rendered_scale.1).max(1e-9),
            ),
            _ => rendered_scale,
        };
        let text_height = layer.raster_height_px * scale.1;
        let displayed = PdfRect {
            x1: 0.0,
            y1: 0.0,
            x2: displayed_width,
            y2: displayed_height,
        };
        // The inverse maps recognition raster pixels into rendered raster pixels;
        // convert from text-space points `(sx, sy)` into displayed-page points `(rx, ry)`.
        let inverse = layer.preprocess_inverse.map(|[a, b, c, d, e, f]| {
            let (sx, sy) = scale;
            let (rx, ry) = rendered_scale;
            [
                a * rx / sx,
                b * ry / sx,
                c * rx / sy,
                d * ry / sy,
                e * rx,
                f * ry,
            ]
        });
        let matrix = ocr_layer_matrix_in_space(view, rotation, displayed, text_height, inverse)?;
        if !incremental.new_document.has_object(page_id) {
            prepare_incremental_overlay_page(incremental, page_id)?;
        }
        if replace_page_ocr_text(
            incremental,
            structural,
            page_id,
            matrix,
            scale,
            &layer,
            font_cache,
            strip_mode,
        )? {
            ensure_pdf_15_catalog_version_for_actual_text(incremental)?;
        }
    }
    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    Ok(())
}

/// Appends the text layer `instructions` describe to the PDF at
/// `input_path`, whose pages it reads through the file's index, and replaces
/// `output_path` with the result once it is verified. Large documents stream in
/// bounded batches onto the single staged output file, retaining the parsed
/// base xref and page-tree state in memory across batches while sharing one
/// deduplicated OCR font.
#[cfg(test)]
pub(crate) fn write_ocr_text_layer_path(
    input_path: &Path,
    output_path: &Path,
    instructions: &OcrTextLayerFile<PathBuf>,
) -> Result<()> {
    // The staged copy must hold the revision the layer was built on.
    let source_witness = evb_native_support::output::PathRevisionWitness::capture(input_path)
        .map_err(|error| domain_error(NativeErrorCode::Io, error.to_string()))?;
    let mut batches = instructions.pages.chunks(OCR_STREAMING_BATCH_PAGES);
    let first_batch = batches
        .next()
        .ok_or("ocr-text-layer requires at least one page")?;
    let mut font_cache = OcrFontCache::default();
    let page_numbers: Vec<u32> = instructions.pages.iter().map(|p| p.page_number).collect();
    let (file, len) = open_source_file(input_path)?;
    let (source_pdf, mut incremental, _page_count, page_lookup) =
        open_ocr_append_base(file, len, &page_numbers)?;
    let mut xref_budget = source_pdf.xref_budget();
    let strip_mode = instructions.strip_hidden_text;
    apply_ocr_text_layer_with_lookup(
        &mut incremental,
        Some(&source_pdf as StructuralSource),
        &page_lookup,
        first_batch,
        &mut font_cache,
        strip_mode,
        |path: &PathBuf| load_ocr_page_layer(path),
    )?;
    let first_revision_bytes = build_incremental_revision(&mut incremental)?;
    let first_expected_object_ids = collect_incremental_append_object_ids(&incremental);
    let mut first_next_budget = xref_budget;
    incremental.check_xref_budget(
        &mut first_next_budget,
        &first_revision_bytes,
        &first_expected_object_ids,
    )?;
    let mut first_pending = Some((
        first_revision_bytes,
        first_expected_object_ids,
        first_next_budget,
    ));
    with_staged_incremental_output_for_revision(
        input_path,
        output_path,
        Some(&source_witness),
        move |staged_output_path| {
            // Rebind stream range reads to the private staged snapshot so later
            // batches never read from `input_path` after staging and no handle
            // to `input_path` remains open across atomic publication.
            let staged_file = File::open(staged_output_path).map_err(io_domain_error)?;
            let source_pdf = source_pdf.with_byte_source(staged_file);
            if let Some((revision_bytes, expected_object_ids, next_budget)) = first_pending.take() {
                write_incremental_revision(
                    staged_output_path,
                    &incremental,
                    &revision_bytes,
                    &expected_object_ids,
                )?;
                incremental.advance_verified_revision_bytes(&revision_bytes)?;
                xref_budget = next_budget;
            }
            for batch in batches {
                apply_ocr_text_layer_with_lookup(
                    &mut incremental,
                    Some(&source_pdf as StructuralSource),
                    &page_lookup,
                    batch,
                    &mut font_cache,
                    strip_mode,
                    |path: &PathBuf| load_ocr_page_layer(path),
                )?;
                let revision_bytes = build_incremental_revision(&mut incremental)?;
                let expected_object_ids = collect_incremental_append_object_ids(&incremental);
                let mut next_budget = xref_budget;
                incremental.check_xref_budget(
                    &mut next_budget,
                    &revision_bytes,
                    &expected_object_ids,
                )?;
                write_incremental_revision(
                    staged_output_path,
                    &incremental,
                    &revision_bytes,
                    &expected_object_ids,
                )?;
                incremental.advance_verified_revision_bytes(&revision_bytes)?;
                xref_budget = next_budget;
            }
            Ok(())
        },
    )
}

/// The append base `source` holds, with the text layer `pages` write
/// into it, and the document's page count.
fn ocr_text_layer_base<S: ByteSource, P>(
    source: S,
    len: u64,
    pages: &[OcrTextLayerPage<P>],
    font_cache: &mut OcrFontCache,
    strip_mode: StripHiddenText,
    load_layer: impl FnMut(&P) -> Result<OcrStructuredPageLayer>,
) -> Result<(IncrementalDocument, u32)> {
    let page_numbers: Vec<u32> = pages.iter().map(|p| p.page_number).collect();
    let (source, mut incremental, page_count, page_lookup) =
        open_ocr_append_base(source, len, &page_numbers)?;
    apply_ocr_text_layer_with_lookup(
        &mut incremental,
        Some(&source as StructuralSource),
        &page_lookup,
        pages,
        font_cache,
        strip_mode,
        load_layer,
    )?;
    Ok((incremental, page_count))
}

/// The browser's `ocrTextLayer` operation: appends the text layer to the
/// document `source` holds, through `write` as a save appends its revision.
/// Instructions name serialized page layers by the index `page_layer` reads
/// them at. Returns the document's page count.
pub(crate) fn ocr_text_layer_to_source<S: ByteSource>(
    source: S,
    len: u64,
    instructions: &[u8],
    page_layer: impl Fn(usize) -> Result<Vec<u8>>,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    let instructions: OcrTextLayerFile<usize> =
        parse_json_sidecar_bytes(instructions, "OCR text-layer instructions")?;
    validate_ocr_text_layer(&instructions)?;
    let strip_mode = instructions.strip_hidden_text;
    let mut font_cache = OcrFontCache::default();
    let (mut incremental, page_count) = ocr_text_layer_base(
        source,
        len,
        &instructions.pages,
        &mut font_cache,
        strip_mode,
        |&index| parse_ocr_page_layer(&page_layer(index)?, &format!("{index}")),
    )?;
    let revision = appended_revision_bytes(&mut incremental)?;
    validate_incremental_append_bytes(
        &write(&revision)?,
        len,
        incremental.previous_xref_start(),
        &collect_incremental_append_object_ids(&incremental),
    )?;
    Ok(page_count)
}

/// Desktop host-file `ocr-text-layer`: streams `OCR_STREAMING_BATCH_PAGES`
/// (64-page) batches onto the sink file with one shared `OcrFontCache` and one
/// retained append base, advancing `/Prev`, the object allocator, and visible
/// sink length only after `write_at` and readback verification succeed.
pub(crate) fn ocr_text_layer_to_source_batched<S: ByteSource>(
    source: S,
    len: u64,
    instructions: &[u8],
    page_layer: impl Fn(usize) -> Result<Vec<u8>>,
    mut write_at: impl FnMut(u64, &[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    let instructions: OcrTextLayerFile<usize> =
        parse_json_sidecar_bytes(instructions, "OCR text-layer instructions")?;
    validate_ocr_text_layer(&instructions)?;
    let strip_mode = instructions.strip_hidden_text;
    let mut font_cache = OcrFontCache::default();
    let load_page = |&index: &usize| -> Result<OcrStructuredPageLayer> {
        parse_ocr_page_layer(&page_layer(index)?, &format!("{index}"))
    };
    let page_numbers: Vec<u32> = instructions.pages.iter().map(|p| p.page_number).collect();
    let (source_pdf, mut incremental, page_count, page_lookup) =
        open_ocr_append_base(source, len, &page_numbers)?;
    let mut xref_budget = source_pdf.xref_budget();
    let mut current_len = len;

    for batch in instructions.pages.chunks(OCR_STREAMING_BATCH_PAGES) {
        apply_ocr_text_layer_with_lookup(
            &mut incremental,
            Some(&source_pdf as StructuralSource),
            &page_lookup,
            batch,
            &mut font_cache,
            strip_mode,
            load_page,
        )?;
        let revision = appended_revision_bytes(&mut incremental)?;
        let expected_object_ids = collect_incremental_append_object_ids(&incremental);
        let mut next_budget = xref_budget;
        incremental.check_xref_budget(&mut next_budget, &revision, &expected_object_ids)?;
        let written = write_at(current_len, &revision)?;
        validate_incremental_append_bytes(
            &written,
            current_len,
            incremental.previous_xref_start(),
            &expected_object_ids,
        )?;
        if written != revision {
            return Err(
                "OCR incremental append readback bytes do not match written revision".into(),
            );
        }
        let next_len = current_len
            .checked_add(u64::try_from(revision.len())?)
            .ok_or("OCR incremental output size overflow")?;
        incremental.advance_verified_revision_bytes(&revision)?;
        xref_budget = next_budget;
        current_len = next_len;
    }
    Ok(page_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::content::{Content, Operation as ContentOperation};

    fn rect(x1: f64, y1: f64, x2: f64, y2: f64) -> PdfRect {
        PdfRect { x1, y1, x2, y2 }
    }

    fn apply(matrix: [f64; 6], x: f64, y: f64) -> (f64, f64) {
        (
            matrix[0] * x + matrix[2] * y + matrix[4],
            matrix[1] * x + matrix[3] * y + matrix[5],
        )
    }

    fn assert_point(actual: (f64, f64), expected: (f64, f64)) {
        assert!(
            (actual.0 - expected.0).abs() < 1e-9 && (actual.1 - expected.1).abs() < 1e-9,
            "{actual:?} != {expected:?}"
        );
    }

    #[test]
    fn maps_the_displayed_top_left_corner_for_every_rotation() {
        // A 200x100 page view offset by (10, 20); Tesseract saw the raster
        // in display orientation, so its page is 100x200 when turned.
        let view = rect(10.0, 20.0, 210.0, 120.0);
        let cases = [
            (0, rect(0.0, 0.0, 400.0, 200.0), (10.0, 120.0)),
            (90, rect(0.0, 0.0, 200.0, 400.0), (10.0, 20.0)),
            (180, rect(0.0, 0.0, 400.0, 200.0), (210.0, 20.0)),
            (270, rect(0.0, 0.0, 200.0, 400.0), (210.0, 120.0)),
        ];
        for (rotation, source, top_left) in cases {
            let matrix = ocr_layer_matrix(view, rotation, source, None).unwrap();
            // The displayed top-left corner of the raster is (0, height).
            assert_point(apply(matrix, 0.0, source.height()), top_left);
        }
    }

    #[test]
    fn composes_the_preprocessing_inverse_in_raster_pixels() {
        let view = rect(0.0, 0.0, 100.0, 100.0);
        let source = rect(0.0, 0.0, 1000.0, 1000.0);
        // The preprocessed raster is the rendered raster shifted right by
        // 10 px and down by 20 px; the inverse shifts it back.
        let inverse = [1.0, 0.0, 0.0, 1.0, -10.0, -20.0];
        let matrix = ocr_layer_matrix(view, 0, source, Some(inverse)).unwrap();
        // 10 px of a 1000 px raster over a 100 pt page is 1 pt; the raster's
        // y goes down, so 20 px up the raster is 2 pt up the page.
        assert_point(apply(matrix, 500.0, 500.0), (49.0, 52.0));
    }

    #[test]
    fn maps_quarter_turned_recognition_rasters_without_aspect_distortion() {
        // Portrait PDF page 612 x 792 pt rendered at 2x (1224 x 1584 px).
        let view = rect(0.0, 0.0, 612.0, 792.0);
        let displayed = rect(0.0, 0.0, 612.0, 792.0);
        let (w_rend, h_rend): (f64, f64) = (1224.0, 1584.0);
        let (rx, ry): (f64, f64) = (612.0 / w_rend, 792.0 / h_rend);

        // 90° CW scanned page -> rotated 90° CCW to (1584 x 1224) for OCR:
        // x_rend = w_rend - y_ocr, y_rend = x_ocr => [0, 1, -1, 0, w_rend, 0]
        let inv_90 = [0.0, 1.0, -1.0, 0.0, w_rend, 0.0];
        let (w_ocr, h_ocr) = (h_rend, w_rend);
        let sx = (inv_90[0] * rx).hypot(inv_90[1] * ry);
        let sy = (inv_90[2] * rx).hypot(inv_90[3] * ry);
        let text_height = h_ocr * sy;
        let inv_pts = [
            inv_90[0] * rx / sx,
            inv_90[1] * ry / sx,
            inv_90[2] * rx / sy,
            inv_90[3] * ry / sy,
            inv_90[4] * rx,
            inv_90[5] * ry,
        ];
        let matrix_90 =
            ocr_layer_matrix_in_space(view, 0, displayed, text_height, Some(inv_pts)).unwrap();
        // Verify determinant is +1 (pure rotation, zero scaling or reflection).
        let det_90 = matrix_90[0] * matrix_90[3] - matrix_90[1] * matrix_90[2];
        assert!((det_90 - 1.0).abs() < 1e-9, "det_90={det_90}");
        // Word corner at OCR (100, 200) -> rendered (1024, 100) -> PDF (512, 742).
        assert_point(
            apply(matrix_90, 100.0 * sx, (h_ocr - 200.0) * sy),
            (512.0, 742.0),
        );
        // Word corner at OCR (300, 240) -> rendered (984, 300) -> PDF (492, 642).
        assert_point(
            apply(matrix_90, 300.0 * sx, (h_ocr - 240.0) * sy),
            (492.0, 642.0),
        );

        // 270° CW scanned page -> rotated 90° CW to (1584 x 1224) for OCR:
        // x_rend = y_ocr, y_rend = h_rend - x_ocr => [0, -1, 1, 0, 0, h_rend]
        let inv_270 = [0.0, -1.0, 1.0, 0.0, 0.0, h_rend];
        let inv_pts_270 = [
            inv_270[0] * rx / sx,
            inv_270[1] * ry / sx,
            inv_270[2] * rx / sy,
            inv_270[3] * ry / sy,
            inv_270[4] * rx,
            inv_270[5] * ry,
        ];
        let matrix_270 =
            ocr_layer_matrix_in_space(view, 0, displayed, text_height, Some(inv_pts_270)).unwrap();
        let det_270 = matrix_270[0] * matrix_270[3] - matrix_270[1] * matrix_270[2];
        assert!((det_270 - 1.0).abs() < 1e-9, "det_270={det_270}");
        // OCR (100, 200) -> rendered (200, 1484) -> PDF (100, 50).
        assert_point(
            apply(matrix_270, 100.0 * sx, (h_ocr - 200.0) * sy),
            (100.0, 50.0),
        );

        // Also validate full layer serialization + PDF round-trip for a 90° turned raster.
        let mut layer = serde_json::from_value::<OcrStructuredPageLayer>(serde_json::json!({
            "rasterWidthPx": w_ocr,
            "rasterHeightPx": h_ocr,
            "renderedWidthPx": w_rend,
            "renderedHeightPx": h_rend,
            "preprocessInverse": inv_90,
            "blocks": [{
                "lines": [{
                    "bbox": [100, 200, 300, 240],
                    "direction": "ltr",
                    "words": [{
                        "text": "Rotated",
                        "bbox": [100, 200, 300, 240],
                        "direction": "ltr",
                        "spaceAfter": false,
                    }],
                }],
            }],
        }))
        .unwrap();
        layer.validate().unwrap();
        assert_eq!(layer.rendered_width_px, Some(w_rend));
        assert_eq!(layer.rendered_height_px, Some(h_rend));
    }

    /// A one-block layer on a 600 x 400 raster: each line is
    /// `(baseline, text angle, words)` and each word `(text, box, direction)`.
    fn layer_json(lines: &[TestLine]) -> serde_json::Value {
        let lines = lines
            .iter()
            .map(|(baseline, text_angle, words)| {
                let bbox = words
                    .iter()
                    .fold([f64::MAX, f64::MAX, 0.0, 0.0], |union, word| {
                        [
                            union[0].min(word.1[0]),
                            union[1].min(word.1[1]),
                            union[2].max(word.1[2]),
                            union[3].max(word.1[3]),
                        ]
                    });
                let mut line = serde_json::json!({
                    "bbox": bbox,
                    "direction": words.first().map_or("ltr", |word| word.2),
                    "words": words.iter().map(|(text, bbox, direction)| serde_json::json!({
                        "text": text, "bbox": bbox, "direction": direction, "spaceAfter": true,
                    })).collect::<Vec<_>>(),
                });
                if !baseline.is_null() {
                    line["baseline"] = baseline.clone();
                }
                if !text_angle.is_null() {
                    line["textAngle"] = text_angle.clone();
                }
                line
            })
            .collect::<Vec<_>>();
        serde_json::json!({"rasterWidthPx": 600, "rasterHeightPx": 400, "blocks": [{"lines": lines}]})
    }

    type TestWord = (&'static str, [f64; 4], &'static str);
    type TestLine = (serde_json::Value, serde_json::Value, Vec<TestWord>);

    fn upright(words: Vec<TestWord>) -> TestLine {
        (serde_json::Value::Null, serde_json::Value::Null, words)
    }

    #[test]
    fn validates_structured_layers_strictly() {
        let valid = layer_json(&[upright(vec![("word", [10.0, 20.0, 60.0, 40.0], "ltr")])]);
        assert!(parse_ocr_page_layer(&serde_json::to_vec(&valid).unwrap(), "0").is_ok());
        let refused = |edit: &dyn Fn(&mut serde_json::Value), reason: &str| {
            let mut layer = valid.clone();
            edit(&mut layer);
            let error = parse_ocr_page_layer(&serde_json::to_vec(&layer).unwrap(), "0")
                .unwrap_err()
                .to_string();
            assert!(error.contains(reason), "{reason}: {error}");
        };
        refused(&|layer| layer["extra"] = 1.into(), "unknown field");
        refused(
            &|layer| layer["blocks"][0]["lines"][0]["words"][0]["extra"] = 1.into(),
            "unknown field",
        );
        refused(
            &|layer| layer["rasterWidthPx"] = 0.5.into(),
            "raster dimensions",
        );
        refused(
            &|layer| layer["rasterHeightPx"] = 1e40.into(),
            "raster dimensions",
        );
        refused(
            &|layer| {
                layer["blocks"][0]["lines"][0]["words"][0]["bbox"] =
                    serde_json::json!([10, 20, 601, 40])
            },
            "word boxes",
        );
        refused(
            &|layer| {
                layer["blocks"][0]["lines"][0]["words"][0]["bbox"] =
                    serde_json::json!([10, 40, 60, 40])
            },
            "word boxes",
        );
        refused(
            &|layer| layer["blocks"][0]["lines"][0]["bbox"] = serde_json::json!([-1, 20, 60, 40]),
            "line boxes",
        );
        for text in ["", " word", "word ", "wo\u{0}rd", "wo\nrd"] {
            refused(
                &|layer| layer["blocks"][0]["lines"][0]["words"][0]["text"] = text.into(),
                "words must hold text",
            );
        }
        refused(
            &|layer| layer["blocks"][0]["lines"][0]["words"][0]["direction"] = "ttb".into(),
            "unknown variant",
        );
        refused(
            &|layer| {
                let line = &mut layer["blocks"][0]["lines"][0];
                line["baseline"] = serde_json::json!({"slope": 0.01, "intercept": -3});
                line["textAngle"] = 90.into();
            },
            "not both",
        );
        refused(
            &|layer| layer["blocks"][0]["lines"][0]["textAngle"] = 1e9.into(),
            "text angles",
        );
        refused(
            &|layer| layer["blocks"][0]["lines"][0]["words"] = serde_json::json!([]),
            "at least one word",
        );
        refused(
            &|layer| layer["blocks"][0]["lines"] = serde_json::json!([]),
            "at least one line",
        );
        for (inverse, reason) in [
            (
                serde_json::json!([1, 0, 0, 1, 1e40, 0]),
                "preprocessing inverse",
            ),
            (
                serde_json::json!([0, 0, 0, 0, 0, 0]),
                "preprocessing inverse",
            ),
            (serde_json::json!([1, 0, 0, 1, 0]), "invalid length"),
        ] {
            refused(
                &|layer| layer["preprocessInverse"] = inverse.clone(),
                reason,
            );
        }
        assert!(parse_ocr_page_layer(b"", "0")
            .unwrap_err()
            .to_string()
            .contains("between 1 and"));
    }

    #[test]
    fn restores_the_rendering_mode_and_refuses_mixed_text_objects() {
        let mut scan = PageTextScan::default();
        let restored = Content::decode_strict(b"q BT 3 Tr (a) Tj ET Q BT (b) Tj ET").unwrap();
        assert_eq!(
            scan.scan_stream(&restored.operations, |_, _, _, _, _| false),
            vec![3]
        );
        assert!(scan.painted && scan.hidden && scan.unsupported.is_none());

        let mut scan = PageTextScan::default();
        let mixed = Content::decode_strict(b"BT 3 Tr (a) Tj 0 Tr (b) Tj ET").unwrap();
        scan.scan_stream(&mixed.operations, |_, _, _, _, _| false);
        assert_eq!(
            scan.unsupported,
            Some("hidden and visible text share one text object")
        );
    }

    #[test]
    fn refuses_a_text_object_split_across_content_streams() {
        let mut scan = PageTextScan::default();
        let first = Content::decode_strict(b"BT 3 Tr (a) Tj").unwrap();
        let second = Content::decode_strict(b"0 Tr (b) Tj ET").unwrap();
        scan.scan_stream(&first.operations, |_, _, _, _, _| false);
        scan.scan_stream(&second.operations, |_, _, _, _, _| false);
        assert_eq!(
            scan.unsupported,
            Some("hidden and visible text share one text object")
        );
    }

    #[test]
    fn clip_only_text_is_neither_painted_nor_hidden_and_cannot_be_replaced() {
        let mut scan = PageTextScan::default();
        let clip = Content::decode_strict(b"BT 7 Tr (a) Tj ET").unwrap();
        assert!(scan
            .scan_stream(&clip.operations, |_, _, _, _, _| false)
            .is_empty());
        assert!(!scan.painted && !scan.hidden);
        assert_eq!(
            scan.unsupported,
            Some("text clipping rendering modes cannot be replaced safely")
        );
    }

    #[test]
    fn a_saved_mode_survives_the_end_of_a_content_stream() {
        let mut scan = PageTextScan::default();
        let first = Content::decode_strict(b"q 3 Tr BT (a) Tj ET").unwrap();
        let second = Content::decode_strict(b"Q BT (b) Tj ET").unwrap();
        scan.scan_stream(&first.operations, |_, _, _, _, _| false);
        scan.scan_stream(&second.operations, |_, _, _, _, _| false);
        assert!(scan.hidden && scan.painted);
    }

    #[test]
    fn reports_the_mode_a_form_inherits_where_it_is_drawn() {
        let mut scan = PageTextScan::default();
        let content = Content::decode_strict(b"q 3 Tr /Fm0 Do Q /Fm1 Do").unwrap();
        let mut draws = Vec::new();
        scan.scan_stream(&content.operations, |name, mode, _, _, _| {
            draws.push((name.unwrap().to_vec(), mode));
            false
        });
        assert_eq!(draws, vec![(b"Fm0".to_vec(), 3), (b"Fm1".to_vec(), 0)]);
    }

    #[test]
    fn recognizes_only_a_whole_stream_framed_as_an_evb_layer() {
        assert!(is_evb_ocr_layer_stream(
            b"% EVB_VIEWER_OCR_LAYER_BEGIN\nq\nBT\n3 Tr\n<0054> Tj\nET\nQ\n% EVB_VIEWER_OCR_LAYER_END\n"
        ));
        assert!(is_evb_ocr_layer_stream(
            b"% EVB_VIEWER_OCR_LAYER_BEGIN\r\n/EvbOcrLayer Do\r\n% EVB_VIEWER_OCR_LAYER_END"
        ));
        for not_a_layer in [
            &b"% copied from EVB_VIEWER_OCR_LAYER_BEGIN in a PDF comment"[..],
            b"% EVB_VIEWER_OCR_LAYER_BEGIN\n/EvbOcrLayer Do",
            b"BT 3 Tr (text) Tj ET\n% EVB_VIEWER_OCR_LAYER_END",
            b"0 0 10 10 re f\n% EVB_VIEWER_OCR_LAYER_BEGIN\nBT 3 Tr (x) Tj ET\n% EVB_VIEWER_OCR_LAYER_END",
        ] {
            assert!(!is_evb_ocr_layer_stream(not_a_layer));
        }
    }

    #[test]
    fn reads_an_evb_layer_one_recognized_line_per_line_with_where_it_stands() {
        // The writer's shape: per-glyph `Tm` on a rotated line, Tesseract's
        // word step with a sub-point baseline shift, a `Td` one line down, and
        // a second block.
        let layer = b"% EVB_VIEWER_OCR_LAYER_BEGIN\nq\nBT\n3 Tr\n/F 34 Tf\n\
0.999 0.038 -0.038 0.999 233 2863 Tm\n<006300750020> Tj\n\
0.999 0.038 -0.038 0.999 260 2864 Tm\n<0052006500660020> Tj\n\
73.061 -0.276 Td\n0.999 0.038 -0.038 0.999 310 2866 Tm\n<0066007500200020> Tj\n\
-663.739 -34.014 Td\n0.999 0.038 -0.038 0.999 236 2829 Tm\n[<0054002E> -200 <0061>] TJ\nET\n\
BT\n/F 34 Tf\n1 0 0 1 1000 2863 Tm\n<017F0069> Tj\nET\nQ\n% EVB_VIEWER_OCR_LAYER_END\n";
        let line = |block, text: &str, left, right, baseline| OcrLayerLine {
            block,
            text: text.into(),
            left,
            right,
            baseline,
            size: 34.0,
            role: None,
            heading_level: None,
            paragraph_break: None,
            table_cell: None,
        };
        assert_eq!(
            evb_ocr_layer_lines(layer),
            Some(vec![
                line(0, "cu Ref fu", 233.0, 310.0, 2863.0),
                line(0, "T.a", 236.0, 236.0, 2829.0),
                line(1, "\u{17f}i", 1000.0, 1000.0, 2863.0),
            ])
        );
    }

    #[test]
    fn round_trips_block_roles_paragraph_breaks_and_table_cells_through_pdf_stream() {
        let layer_value = serde_json::json!({
            "rasterWidthPx": 600,
            "rasterHeightPx": 800,
            "blocks": [
                {
                    "role": "heading",
                    "headingLevel": 1,
                    "lines": [{
                        "bbox": [40, 40, 300, 80],
                        "direction": "ltr",
                        "words": [{"text": "Chapter", "bbox": [40, 40, 300, 80], "direction": "ltr", "spaceAfter": false}]
                    }]
                },
                {
                    "role": "body",
                    "lines": [
                        {
                            "bbox": [40, 110, 400, 134],
                            "direction": "ltr",
                            "words": [{"text": "First", "bbox": [40, 110, 120, 134], "direction": "ltr", "spaceAfter": false}]
                        },
                        {
                            "bbox": [40, 150, 400, 174],
                            "direction": "ltr",
                            "paragraphBreak": true,
                            "words": [{"text": "Second", "bbox": [40, 150, 140, 174], "direction": "ltr", "spaceAfter": false}]
                        }
                    ]
                },
                {
                    "role": "table",
                    "tableCell": {"tableId": 0, "row": 0, "col": 1, "rowSpan": 1, "colSpan": 2},
                    "lines": [{
                        "bbox": [200, 240, 380, 264],
                        "direction": "ltr",
                        "words": [{"text": "Verb", "bbox": [200, 240, 280, 264], "direction": "ltr", "spaceAfter": false}]
                    }]
                }
            ]
        });
        let parsed = parse_ocr_page_layer(
            serde_json::to_vec(&layer_value).unwrap().as_slice(),
            "roles-round-trip",
        )
        .unwrap();
        let fonts = OcrPageFonts {
            bmp: Some(b"EVBOcr_f-0-0".to_vec()),
            companion: None,
        };
        let content = crate::ocr_layer_contents::layer_content(
            &parsed,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            (1.0, 1.0),
            &fonts,
        )
        .unwrap();
        let decoded = evb_ocr_layer_lines(&content.bytes).expect("lines decode");
        assert_eq!(decoded.len(), 4);
        assert_eq!(decoded[0].role, Some(OcrBlockRole::Heading));
        assert_eq!(decoded[0].heading_level, Some(1));
        assert_eq!(decoded[0].paragraph_break, None);
        assert_eq!(decoded[1].role, Some(OcrBlockRole::Body));
        assert_eq!(decoded[1].paragraph_break, None);
        assert_eq!(decoded[2].role, Some(OcrBlockRole::Body));
        assert_eq!(decoded[2].paragraph_break, Some(true));
        assert_eq!(decoded[3].role, Some(OcrBlockRole::Table));
        assert_eq!(
            decoded[3].table_cell,
            Some(OcrTableCellLocation {
                table_id: 0,
                row: 0,
                col: 1,
                row_span: Some(1),
                col_span: Some(2),
            })
        );
    }

    #[test]
    fn rejects_empty_evb_ocr_layer_stream() {
        assert_eq!(
            evb_ocr_layer_lines(
                b"% EVB_VIEWER_OCR_LAYER_BEGIN\n/EvbOcrLayer Do\n% EVB_VIEWER_OCR_LAYER_END\n"
            ),
            None
        );
    }

    /// A one-page PDF whose content draws `/Im0`, an image with `image` added
    /// to its dictionary, and `/F1` text, on a 600 x 800 page.
    fn scanned_page_pdf(content: &[u8], image: Dictionary) -> Vec<u8> {
        let mut document = Document::with_version("1.5");
        let mut image_dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        };
        image_dict.extend(&image);
        let image_id = document.add_object(Stream::new(image_dict, vec![0]));
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content_id = document.add_object(Stream::new(dictionary! {}, content.to_vec()));
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im0" => image_id },
                "Font" => dictionary! { "F1" => font_id },
            },
            "Contents" => content_id,
        });
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    /// What the visibility report says of the page: (painted text, hidden text).
    fn painted_and_hidden(pdf: &[u8]) -> (bool, bool) {
        let report: serde_json::Value = serde_json::from_slice(
            &ocr_text_visibility_from_source(pdf, pdf.len() as u64, &[1], false).unwrap(),
        )
        .unwrap();
        let page = &report["pages"][0];
        (
            page["paintedText"].as_bool().unwrap(),
            page["hiddenText"].as_bool().unwrap(),
        )
    }

    /// The operators the writer leaves on the page after removing earlier OCR text.
    fn operators_after_strip(pdf: &[u8]) -> Vec<String> {
        let (source, mut incremental) = incremental_from_bytes(pdf).unwrap();
        let page_id = PageTreeResolver::new(&incremental.previous_document)
            .unwrap()
            .page_id(&incremental.previous_document, 1)
            .unwrap();
        prepare_incremental_overlay_page(&mut incremental, page_id).unwrap();
        let structural = Some(&source as StructuralSource);
        strip_previous_ocr_text(&mut incremental, structural, page_id, StripHiddenText::All)
            .unwrap();
        incremental
            .new_document
            .get_page_contents(page_id)
            .into_iter()
            .flat_map(|id| {
                let bytes = read_content_stream(&incremental, structural, id)
                    .unwrap()
                    .unwrap();
                Content::decode_strict(&bytes).unwrap().operations
            })
            .map(|operation| operation.operator)
            .collect()
    }

    const UNDER_SCAN: &[u8] =
        b"BT 1 1 1 rg /F1 14 Tf 1 0 0 1 76 700 Tm (temps-la) Tj ET q 600 0 0 800 0 0 cm /Im0 Do Q";

    #[test]
    fn text_under_an_opaque_full_page_scan_is_hidden_ocr_and_removed() {
        let pdf = scanned_page_pdf(UNDER_SCAN, Dictionary::new());
        assert_eq!(painted_and_hidden(&pdf), (false, true));
        let operators = operators_after_strip(&pdf);
        assert!(!operators.iter().any(|operator| operator == "Tj"));
        assert!(operators.iter().any(|operator| operator == "Do"));
    }

    #[test]
    fn text_a_scan_does_not_fully_hide_stays_the_pages_own() {
        let partial = b"BT /F1 14 Tf 1 0 0 1 76 700 Tm (a) Tj ET q 300 0 0 800 0 0 cm /Im0 Do Q";
        let after = b"q 600 0 0 800 0 0 cm /Im0 Do Q BT /F1 14 Tf 1 0 0 1 76 700 Tm (a) Tj ET";
        let clipped = b"BT /F1 14 Tf 1 0 0 1 76 700 Tm (a) Tj ET q 0 0 300 300 re W n 600 0 0 800 0 0 cm /Im0 Do Q";
        let optional = b"BT /F1 14 Tf 1 0 0 1 76 700 Tm (a) Tj ET /OC /L0 BDC q 600 0 0 800 0 0 cm /Im0 Do Q EMC";
        for content in [&partial[..], &after[..], &clipped[..], &optional[..]] {
            let pdf = scanned_page_pdf(content, Dictionary::new());
            assert_eq!(
                painted_and_hidden(&pdf),
                (true, false),
                "{}",
                String::from_utf8_lossy(content)
            );
            assert!(operators_after_strip(&pdf)
                .iter()
                .any(|operator| operator == "Tj"));
        }
        for image in [
            dictionary! { "SMask" => Object::Null },
            dictionary! { "Mask" => vec![0.into(), 0.into()] },
            dictionary! { "ImageMask" => true },
        ] {
            let pdf = scanned_page_pdf(UNDER_SCAN, image);
            assert_eq!(painted_and_hidden(&pdf), (true, false));
        }
    }

    #[test]
    fn reused_resourceless_form_inspects_each_calling_scope_regardless_of_draw_order() {
        let build_reused_form_pdf = |draw_order: &[u8], hidden_text: bool| -> Vec<u8> {
            let mut doc = Document::with_version("1.5");
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let gray_path_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                },
                b"0.5 g 0 0 50 50 re f".to_vec(),
            ));
            let text_stream = if hidden_text {
                b"BT /F1 12 Tf 3 Tr 1 0 0 1 10 50 Tm (Searchable words) Tj ET".to_vec()
            } else {
                b"BT /F1 12 Tf 1 0 0 1 10 50 Tm (Searchable words) Tj ET".to_vec()
            };
            let text_form_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                },
                text_stream,
            ));
            // Resource-less shared Form delegates `/Item Do` to its caller's resource scope.
            let shared_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                },
                b"/Item Do".to_vec(),
            ));
            let form_a_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "Shared" => shared_id, "Item" => gray_path_id },
                    },
                },
                b"/Shared Do".to_vec(),
            ));
            let form_b_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "Shared" => shared_id, "Item" => text_form_id },
                    },
                },
                b"/Shared Do".to_vec(),
            ));
            let content_id = doc.add_object(Stream::new(dictionary! {}, draw_order.to_vec()));
            let pages_id = doc.new_object_id();
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "A" => form_a_id, "B" => form_b_id },
                },
                "Contents" => content_id,
            });
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![page_id.into()],
                    "Count" => 1,
                }),
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            bytes
        };

        let inspect = |pdf: &[u8]| -> (bool, bool, Option<String>) {
            let report: serde_json::Value = serde_json::from_slice(
                &ocr_text_visibility_from_source(pdf, pdf.len() as u64, &[1], false).unwrap(),
            )
            .unwrap();
            let page = &report["pages"][0];
            (
                page["paintedText"].as_bool().unwrap(),
                page["hiddenText"].as_bool().unwrap(),
                page["uncertain"].as_str().map(str::to_string),
            )
        };

        // Visible text in Form B: reversing A -> B vs B -> A must give identical verdicts and refuse overlay in both.
        let ab = build_reused_form_pdf(b"/A Do /B Do", false);
        let ba = build_reused_form_pdf(b"/B Do /A Do", false);
        assert_eq!(inspect(&ab), (true, false, None));
        assert_eq!(inspect(&ba), (true, false, None));
        for bytes in [&ab, &ba] {
            let loaded = Document::load_mem(bytes).unwrap();
            let page_id = loaded.get_pages()[&1];
            assert!(
                form_text_omission(&loaded, page_id).is_err(),
                "overlay must refuse Form text in both draw orders"
            );
        }

        // Hidden 3 Tr text in Form B: both orders must report uncertainty and refuse overlay.
        let ab_hidden = build_reused_form_pdf(b"/A Do /B Do", true);
        let ba_hidden = build_reused_form_pdf(b"/B Do /A Do", true);
        let (_, _, ab_uncertain) = inspect(&ab_hidden);
        let (_, _, ba_uncertain) = inspect(&ba_hidden);
        assert!(ab_uncertain.is_some());
        assert_eq!(ab_uncertain, ba_uncertain);
        for bytes in [&ab_hidden, &ba_hidden] {
            let loaded = Document::load_mem(bytes).unwrap();
            let page_id = loaded.get_pages()[&1];
            assert!(form_text_omission(&loaded, page_id).is_err());
        }

        // Active-path Form cycle must report uncertainty and fail closed for overlay.
        let mut cycle_doc = Document::with_version("1.5");
        let f1_id = cycle_doc.new_object_id();
        let f2_id = cycle_doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Loop" => f1_id } },
            },
            b"/Loop Do".to_vec(),
        ));
        cycle_doc.objects.insert(
            f1_id,
            Object::Stream(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! { "XObject" => dictionary! { "Next" => f2_id } },
                },
                b"/Next Do".to_vec(),
            )),
        );
        let content_id = cycle_doc.add_object(Stream::new(dictionary! {}, b"/Start Do".to_vec()));
        let pages_id = cycle_doc.new_object_id();
        let page_id = cycle_doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Start" => f1_id } },
            "Contents" => content_id,
        });
        cycle_doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id =
            cycle_doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        cycle_doc.trailer.set("Root", catalog_id);
        let mut cycle_bytes = Vec::new();
        cycle_doc.save_to(&mut cycle_bytes).unwrap();
        let (_, _, cycle_uncertain) = inspect(&cycle_bytes);
        assert!(
            cycle_uncertain
                .as_deref()
                .is_some_and(|reason| reason.contains("cycle")),
            "expected cycle uncertainty, got {cycle_uncertain:?}"
        );
        assert!(form_text_omission(&cycle_doc, page_id).is_err());
    }

    #[test]
    fn nested_form_wrapped_opaque_scan_covers_and_strips_prior_ocr_text() {
        let build_nested_cover_pdf = |outer_bbox: [f64; 4],
                                      outer_extra: Dictionary,
                                      inner_content: &[u8],
                                      image_extra: Dictionary,
                                      split_streams: bool|
         -> Vec<u8> {
            let mut doc = Document::with_version("1.5");
            let mut image_dict = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 4,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            };
            image_dict.extend(&image_extra);
            let image_id = doc.add_object(Stream::new(image_dict, vec![128; 8]));
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let inner_id = doc.add_object(Stream::new(
                    dictionary! {
                        "Type" => "XObject",
                        "Subtype" => "Form",
                        "BBox" => vec![0.into(), 0.into(), 25.into(), 100.into()],
                        "Matrix" => vec![2.into(), 0.into(), 0.into(), Object::Real(2.0 / 3.0), 0.into(), 0.into()],
                        "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image_id } },
                    },
                    inner_content.to_vec(),
                ));
            let mut outer_dict = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![
                    Object::Real(outer_bbox[0] as f32),
                    Object::Real(outer_bbox[1] as f32),
                    Object::Real(outer_bbox[2] as f32),
                    Object::Real(outer_bbox[3] as f32),
                ],
                "Matrix" => vec![2.into(), 0.into(), 0.into(), 3.into(), 0.into(), 0.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Fx0" => inner_id } },
            };
            outer_dict.extend(&outer_extra);
            let outer_id = doc.add_object(Stream::new(outer_dict, b"/Fx0 Do".to_vec()));
            let contents: Object = if split_streams {
                let s1 = doc.add_object(Stream::new(
                    dictionary! {},
                    b"BT /F1 12 Tf 1 0 0 1 10 100 Tm (covered-ocr) Tj ET".to_vec(),
                ));
                let s2 = doc.add_object(Stream::new(dictionary! {}, b"/Fx0 Do".to_vec()));
                vec![s1.into(), s2.into()].into()
            } else {
                doc.add_object(Stream::new(
                    dictionary! {},
                    b"BT /F1 12 Tf 1 0 0 1 10 100 Tm (covered-ocr) Tj ET /Fx0 Do".to_vec(),
                ))
                .into()
            };
            let pages_id = doc.new_object_id();
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 200.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Fx0" => outer_id },
                    "Font" => dictionary! { "F1" => font_id },
                },
                "Contents" => contents,
            });
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![page_id.into()],
                    "Count" => 1,
                }),
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            bytes
        };

        let inner_scan = b"q 25 0 0 100 0 0 cm /Im0 Do Q";

        // 1. Nested Haywood-style /Fx0 -> /Fx0 -> /Im0 opaque cover: detected as covered and stripped.
        let nested_pdf = build_nested_cover_pdf(
            [0.0, 0.0, 50.0, 67.0],
            Dictionary::new(),
            inner_scan,
            Dictionary::new(),
            false,
        );
        let report: serde_json::Value = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                nested_pdf.as_slice(),
                nested_pdf.len() as u64,
                &[1],
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(report["pages"][0]["paintedText"], false);
        assert_eq!(report["pages"][0]["hiddenText"], true);
        assert!(report["pages"][0]["uncertain"].is_null());
        assert!(report["pages"][0]["unsupported"].is_null());

        let ops = operators_after_strip(&nested_pdf);
        assert!(!ops.iter().any(|op| op == "Tj"));
        assert!(ops.iter().any(|op| op == "Do"));

        // Writing a new OCR layer replaces the stripped old text cleanly while preserving the scan.
        let layer = serde_json::to_vec(&serde_json::json!({
            "rasterWidthPx": 100,
            "rasterHeightPx": 200,
            "blocks": [{"lines": [{
                "bbox": [10, 20, 90, 40],
                "direction": "ltr",
                "words": [{"text": "Haywood", "bbox": [10, 20, 90, 40], "direction": "ltr", "spaceAfter": false}],
            }]}],
        }))
        .unwrap();
        let mut rewritten = nested_pdf.clone();
        ocr_text_layer_to_source(
            nested_pdf.as_slice(),
            nested_pdf.len() as u64,
            br#"{"pages":[{"pageNumber":1,"source":0}]}"#,
            |_| Ok(layer.clone()),
            |revision| {
                rewritten.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();
        let after_report: serde_json::Value = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                rewritten.as_slice(),
                rewritten.len() as u64,
                &[1],
                true,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(after_report["pages"][0]["paintedText"], false);
        assert_eq!(after_report["pages"][0]["evbOcrLayer"], true);
        assert_eq!(
            after_report["pages"][0]["evbOcrLines"][0]["text"],
            "Haywood"
        );

        // Verify rendered pixels are byte-identical before and after OCR rewrite when Poppler is available.
        let render_pgm = |pdf_bytes: &[u8]| -> Option<Vec<u8>> {
            let mut child = std::process::Command::new("pdftoppm")
                .args(["-singlefile", "-gray", "-r", "72"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .ok()?;
            use std::io::Write as _;
            child.stdin.as_mut()?.write_all(pdf_bytes).ok()?;
            drop(child.stdin.take());
            let output = child.wait_with_output().ok()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Some(output.stdout)
        };
        if let (Some(before_pgm), Some(after_pgm)) =
            (render_pgm(&nested_pdf), render_pgm(&rewritten))
        {
            assert!(!before_pgm.is_empty());
            assert_eq!(before_pgm, after_pgm);
        }

        // 2. Shortened-BBox negative control: Form BBox only covers half the page width -> not covered.
        let short_bbox_pdf = build_nested_cover_pdf(
            [0.0, 0.0, 25.0, 67.0],
            Dictionary::new(),
            inner_scan,
            Dictionary::new(),
            false,
        );
        assert_eq!(painted_and_hidden(&short_bbox_pdf), (true, false));
        assert!(operators_after_strip(&short_bbox_pdf)
            .iter()
            .any(|op| op == "Tj"));

        // 3. Masked-image negative controls inside nested Form -> not covered.
        for image_extra in [
            dictionary! { "SMask" => Object::Null },
            dictionary! { "Mask" => vec![0.into(), 0.into()] },
            dictionary! { "ImageMask" => true },
        ] {
            let masked_pdf = build_nested_cover_pdf(
                [0.0, 0.0, 50.0, 67.0],
                Dictionary::new(),
                inner_scan,
                image_extra,
                false,
            );
            assert_eq!(painted_and_hidden(&masked_pdf), (true, false));
            assert!(operators_after_strip(&masked_pdf)
                .iter()
                .any(|op| op == "Tj"));
        }

        // 4. Form /Group, /OC, and inner clipping negative controls -> not covered.
        let group_pdf = build_nested_cover_pdf(
            [0.0, 0.0, 50.0, 67.0],
            dictionary! { "Group" => dictionary! { "S" => "Transparency" } },
            inner_scan,
            Dictionary::new(),
            false,
        );
        let oc_pdf = build_nested_cover_pdf(
            [0.0, 0.0, 50.0, 67.0],
            dictionary! { "OC" => dictionary! { "Type" => "OCG" } },
            inner_scan,
            Dictionary::new(),
            false,
        );
        let clipped_inner_pdf = build_nested_cover_pdf(
            [0.0, 0.0, 50.0, 67.0],
            Dictionary::new(),
            b"q 0 0 10 10 re W n 25 0 0 100 0 0 cm /Im0 Do Q",
            Dictionary::new(),
            false,
        );
        for neg in [&group_pdf, &oc_pdf, &clipped_inner_pdf] {
            assert_eq!(painted_and_hidden(neg), (true, false));
        }

        // 5. Cross-stream refusal contract is preserved for nested Form covers.
        let cross_stream_pdf = build_nested_cover_pdf(
            [0.0, 0.0, 50.0, 67.0],
            Dictionary::new(),
            inner_scan,
            Dictionary::new(),
            true,
        );
        let cross_report: serde_json::Value = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                cross_stream_pdf.as_slice(),
                cross_stream_pdf.len() as u64,
                &[1],
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(cross_report["pages"][0]["paintedText"], false);
        assert_eq!(cross_report["pages"][0]["hiddenText"], true);
        assert!(cross_report["pages"][0]["unsupported"]
            .as_str()
            .is_some_and(|reason| reason.contains("earlier content stream")));
    }

    #[test]
    fn text_visibility_report_matches_the_shared_protocol_fixture() {
        let source = include_str!("../../protocol-fixtures/pdf-page-ops-ocr-text-visibility.json");
        let report: OcrTextVisibilityReport = serde_json::from_str(source).unwrap();
        assert_eq!(report.format, OCR_TEXT_VISIBILITY_FORMAT);
        assert_eq!(report.schema_version, OCR_TEXT_VISIBILITY_SCHEMA_VERSION);
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            serde_json::from_str::<serde_json::Value>(source).unwrap()
        );
        let with_unknown =
            source.replacen("\"pageNumber\": 1,", "\"pageNumber\": 1, \"extra\": 1,", 1);
        assert!(serde_json::from_str::<OcrTextVisibilityReport>(&with_unknown).is_err());
    }

    fn blank_target_pdf(page_count: usize) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let page_ids: Vec<ObjectId> = (0..page_count)
            .map(|_| {
                doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => dictionary! {},
                })
            })
            .collect();
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.into_iter().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => page_count as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    /// A page layer holding one word on a 612 x 792 raster, the size of
    /// `blank_target_pdf`'s pages.
    fn word_layer(word: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "rasterWidthPx": 612,
            "rasterHeightPx": 792,
            "blocks": [{"lines": [{
                "bbox": [20, 80, 200, 100],
                "direction": "ltr",
                "words": [{"text": word, "bbox": [20, 80, 200, 100], "direction": "ltr", "spaceAfter": false}],
            }]}],
        }))
        .unwrap()
    }

    #[test]
    fn an_arabic_page_number_keeps_its_parentheses_when_reopened() {
        let layer = serde_json::json!({
            "rasterWidthPx": 612, "rasterHeightPx": 792,
            "blocks": [{"lines": [{
                "bbox": [20, 80, 200, 100], "direction": "rtl",
                "words": [
                    {"text": "رقم", "bbox": [120, 80, 200, 100], "direction": "rtl", "spaceAfter": true},
                    {"text": "(١٠)", "bbox": [20, 80, 100, 100], "direction": "ltr", "spaceAfter": false}
                ],
            }]}],
        });
        let saved = write_layers(
            &blank_target_pdf(1),
            &[(1, serde_json::to_vec(&layer).unwrap())],
        );
        let data = crate::pdf_source::viewer::read_viewer_data(
            saved.as_slice(),
            saved.len() as u64,
            br#"{"kind":"text","pageNumber":1,"options":{}}"#,
        )
        .unwrap();
        let response: serde_json::Value = serde_json::from_slice(&data).unwrap();
        let text: String = response["content"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["str"].as_str())
            .collect();
        assert_eq!(text, "رقم (١٠)");
    }

    #[test]
    fn corrects_ocr_words_in_place_without_changing_other_pages() {
        for (before, after) in [("Misred", "Misread"), ("ܟܕ", "ܕܝܢ"), ("(١٠)", "(١١)")] {
            let base = write_layers(
                &blank_target_pdf(2),
                &[(1, word_layer(before)), (2, word_layer(before))],
            );
            let payload = serde_json::json!({"ocrCorrection":{"pageIndex":0,"words":[{"index":0,"before":before,"after":after}]}});
            let mutations = read_native_mutations_bytes(payload.to_string().as_bytes()).unwrap();
            let mut saved = base.clone();
            let append = |input: &[u8], out: &mut Vec<u8>| {
                append_native_mutations_to_source(
                    input,
                    input.len() as u64,
                    &mutations,
                    "D:20261213000000Z",
                    |bytes| {
                        out.extend_from_slice(bytes);
                        Ok(bytes.to_vec())
                    },
                )
            };
            append(&base, &mut saved).unwrap();
            let lines = visibility_lines(&saved, &[1, 2]);
            assert_eq!(lines[0][0].1, after);
            assert_eq!(lines[1][0].1, before);
            assert!(append(&saved, &mut Vec::new()).is_err());
            if before == "Misred" {
                let a = page_bounds_of_words(&base, 1);
                let b = page_bounds_of_words(&saved, 1);
                for (old, new) in a[0].iter().zip(b[0]) {
                    assert!((old - new).abs() < 0.01);
                }
            }
        }
    }

    #[test]
    fn corrected_rtl_words_with_numbers_keep_their_box() {
        // The first code shown is a digit, which does not stand at the right edge.
        for (before, after) in [("12א", "13א"), ("12א", "אב"), ("אב", "12א")] {
            let base = write_layers(&blank_target_pdf(1), &[(1, word_layer(before))]);
            let payload = serde_json::json!({"ocrCorrection":{"pageIndex":0,"words":[{"index":0,"before":before,"after":after}]}});
            let mutations = read_native_mutations_bytes(payload.to_string().as_bytes()).unwrap();
            let mut saved = base.clone();
            append_native_mutations_to_source(
                base.as_slice(),
                base.len() as u64,
                &mutations,
                "D:20261213000000Z",
                |bytes| {
                    saved.extend_from_slice(bytes);
                    Ok(bytes.to_vec())
                },
            )
            .unwrap();
            assert_eq!(visibility_lines(&saved, &[1])[0][0].1, after);
            let right_edge = |pdf: &[u8]| {
                drawn_words(&layer_on(pdf, 1))[0]
                    .matrices
                    .iter()
                    .map(|matrix| matrix[4])
                    .fold(f64::NEG_INFINITY, f64::max)
            };
            assert!((right_edge(&base) - 200.0).abs() < 0.01, "{before}");
            assert!(
                (right_edge(&saved) - 200.0).abs() < 0.01,
                "{before} to {after}"
            );
        }
    }

    fn make_line_layer(words: &[(&str, f64, bool)]) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "rasterWidthPx": 400,
            "rasterHeightPx": 250,
            "blocks": [{"lines": [{
                "bbox": [20, 80, 320, 100],
                "direction": "ltr",
                "words": words.iter().map(|&(text, x, space_after)| serde_json::json!({
                    "text": text,
                    "bbox": [x, 80, x + 50.0, 100],
                    "direction": "ltr",
                    "spaceAfter": space_after,
                })).collect::<Vec<_>>(),
            }]}],
        }))
        .unwrap()
    }

    fn correct_word(base: &[u8], index: usize, before: &str, after: &str) -> Result<Vec<u8>> {
        let payload = serde_json::json!({"ocrCorrection": {
            "pageIndex": 0,
            "words": [{"index": index, "before": before, "after": after}],
        }});
        let mutations = read_native_mutations_bytes(payload.to_string().as_bytes()).unwrap();
        let mut saved = base.to_vec();
        append_native_mutations_to_source(
            base,
            base.len() as u64,
            &mutations,
            "D:20261213000000Z",
            |bytes| {
                saved.extend_from_slice(bytes);
                Ok(bytes.to_vec())
            },
        )
        .map(|_| saved)
    }

    #[test]
    fn correcting_an_arabic_number_twice_keeps_the_next_word_and_does_not_grow_the_layer() {
        let layer = make_line_layer(&[("(١٠)", 20., true), ("Page", 80., false)]);
        let base = write_layers(&blank_target_pdf(1), &[(1, layer)]);
        let first = correct_word(&base, 0, "(١٠)", "(١١)").unwrap();
        let second = correct_word(&first, 0, "(١١)", "(١٢)").unwrap();
        assert_eq!(visibility_lines(&second, &[1])[0][0].1, "(١٢) Page");
        assert_eq!(layer_on(&second, 1).len(), layer_on(&base, 1).len());
        let next = correct_word(&second, 1, "Page", "Leaf").unwrap();
        assert_eq!(visibility_lines(&next, &[1])[0][0].1, "(١٢) Leaf");
    }

    #[test]
    fn refuses_ocr_correction_when_earlier_stored_word_contains_space_or_unspaced_pair() {
        let try_correct = |base: &[u8], index| correct_word(base, index, "12", "13");

        // 1. One stored word containing an internal space (`New York`), followed by `12` and `12`:
        // a whitespace-splitting client sends index 2 for the first `12`, which would otherwise
        // silently rewrite the second `12`. Must be refused.
        let spaced_word = write_layers(
            &blank_target_pdf(1),
            &[(
                1,
                make_line_layer(&[
                    ("New York", 20.0, true),
                    ("12", 176.0, true),
                    ("12", 259.0, false),
                ]),
            )],
        );
        assert!(
            try_correct(&spaced_word, 2).is_err(),
            "must refuse correction when an earlier stored word contains whitespace"
        );

        // 2. Two adjacent stored words on the same line without a space between them:
        // whitespace-splitting counts them as one token, shifting later word indices. Must be refused.
        let unspaced_pair = write_layers(
            &blank_target_pdf(1),
            &[(
                1,
                make_line_layer(&[
                    ("New", 20.0, false),
                    ("York", 80.0, true),
                    ("12", 176.0, true),
                    ("12", 259.0, false),
                ]),
            )],
        );
        assert!(
            try_correct(&unspaced_pair, 2).is_err(),
            "must refuse correction when earlier adjacent words on the same line lack whitespace"
        );

        // 3. Control: normal single-token spaced words succeed and update only index 2 (first `12`).
        let normal = write_layers(
            &blank_target_pdf(1),
            &[(
                1,
                make_line_layer(&[
                    ("New", 20.0, true),
                    ("York", 80.0, true),
                    ("12", 176.0, true),
                    ("12", 259.0, false),
                ]),
            )],
        );
        let corrected = try_correct(&normal, 2).expect("normal single-token words must succeed");
        let lines = visibility_lines(&corrected, &[1]);
        assert_eq!(lines[0][0].1, "New York 13 12");
    }

    fn zero_word_layer() -> Vec<u8> {
        br#"{"rasterWidthPx":612,"rasterHeightPx":792,"blocks":[]}"#.to_vec()
    }

    fn count_font_objects(doc: &Document) -> (usize, usize, usize) {
        let mut type0 = 0;
        let mut font_file2 = 0;
        let mut to_unicode = 0;
        for object in doc.objects.values() {
            if let Ok(dict) = object.as_dict() {
                if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Type0") {
                    type0 += 1;
                }
                if dict.has(b"FontFile2") {
                    font_file2 += 1;
                }
                if dict.has(b"ToUnicode") {
                    to_unicode += 1;
                }
            }
        }
        (type0, font_file2, to_unicode)
    }

    #[test]
    fn ocr_text_layer_deduplicates_pdf_ttf_across_pages_and_chunked_revisions() {
        let base = blank_target_pdf(6);
        let page_layers: Vec<Vec<u8>> = (1..=6)
            .map(|page| word_layer(&format!("Page{page}")))
            .collect();

        // Append pages 1..=3 in chunk 1, then pages 4..=6 in chunk 2 (mirroring browser chunked appends).
        let mut combined = base.clone();
        let chunk1_instructions = r#"{"pages":[{"pageNumber":1,"source":0},{"pageNumber":2,"source":1},{"pageNumber":3,"source":2}]}"#;
        let chunk1_base = combined.clone();
        ocr_text_layer_to_source(
            chunk1_base.as_slice(),
            chunk1_base.len() as u64,
            chunk1_instructions.as_bytes(),
            |index| Ok(page_layers[index].clone()),
            |revision| {
                combined.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();

        let chunk2_instructions = r#"{"pages":[{"pageNumber":4,"source":0},{"pageNumber":5,"source":1},{"pageNumber":6,"source":2}]}"#;
        let chunk2_base = combined.clone();
        ocr_text_layer_to_source(
            chunk2_base.as_slice(),
            chunk2_base.len() as u64,
            chunk2_instructions.as_bytes(),
            |index| Ok(page_layers[index + 3].clone()),
            |revision| {
                combined.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();

        let saved = Document::load_mem(&combined).unwrap();
        assert_eq!(count_font_objects(&saved), (1, 1, 1));
        // Every page must reference the exact same shared Type0 font object.
        let pages = saved.get_pages();
        let font_ids: HashSet<ObjectId> = (1..=6u32)
            .map(|page_number| {
                let fonts = page_fonts(&saved, pages[&page_number]).unwrap();
                fonts
                    .values()
                    .find_map(|font| font.as_reference().ok())
                    .unwrap()
            })
            .collect();
        assert_eq!(font_ids.len(), 1);

        let report: serde_json::Value = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                combined.as_slice(),
                combined.len() as u64,
                &[1, 2, 3, 4, 5, 6],
                true,
            )
            .unwrap(),
        )
        .unwrap();
        for page_number in 1..=6usize {
            assert_eq!(
                report["pages"][page_number - 1]["evbOcrLines"][0]["text"],
                format!("Page{page_number}")
            );
        }
    }

    #[test]
    fn ocr_text_layer_streams_multi_batch_desktop_output_with_one_font() {
        // Verify desktop write_ocr_text_layer_path streams cleanly across > OCR_STREAMING_BATCH_PAGES.
        let batch_pages = OCR_STREAMING_BATCH_PAGES + 4;
        let temp_dir = std::env::temp_dir().join(format!(
            "evb-ocr-dedup-batch-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let input_path = temp_dir.join("input.pdf");
        let output_path = temp_dir.join("output.pdf");
        fs::write(&input_path, blank_target_pdf(batch_pages)).unwrap();
        let mut page_instructions = Vec::with_capacity(batch_pages);
        for page_number in 1..=batch_pages {
            let source_path = temp_dir.join(format!("p-{page_number}.json"));
            fs::write(&source_path, word_layer(&format!("BatchPage{page_number}"))).unwrap();
            page_instructions.push(OcrTextLayerPage {
                page_number: page_number as u32,
                source: source_path,
            });
        }
        write_ocr_text_layer_path(
            &input_path,
            &output_path,
            &OcrTextLayerFile {
                pages: page_instructions,
                strip_hidden_text: StripHiddenText::All,
            },
        )
        .unwrap();
        let streamed = Document::load(&output_path).unwrap();
        assert_eq!(count_font_objects(&streamed), (1, 1, 1));
        let streamed_bytes = fs::read(&output_path).unwrap();
        let report: serde_json::Value = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                streamed_bytes.as_slice(),
                streamed_bytes.len() as u64,
                &[1, OCR_STREAMING_BATCH_PAGES as u32, batch_pages as u32],
                true,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(report["pages"][0]["evbOcrLines"][0]["text"], "BatchPage1");
        assert_eq!(
            report["pages"][1]["evbOcrLines"][0]["text"],
            format!("BatchPage{OCR_STREAMING_BATCH_PAGES}")
        );
        assert_eq!(
            report["pages"][2]["evbOcrLines"][0]["text"],
            format!("BatchPage{batch_pages}")
        );
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn ocr_font_fingerprint_bounds_diamond_dag_visits_and_dedups_non_contiguous_chunks() {
        // Construct a 20-level binary diamond DAG (2^20 paths across 21 objects).
        // Without a total visit cap this would perform millions of redundant hashes.
        let mut dag_doc = Document::with_version("1.5");
        let mut child_id = dag_doc.add_object(Object::Integer(1));
        for _ in 0..20 {
            child_id = dag_doc.add_object(Object::Array(vec![
                Object::Reference(child_id),
                Object::Reference(child_id),
            ]));
        }
        assert!(
            font_graph_fingerprint(&dag_doc, None, &Object::Reference(child_id)).is_none(),
            "diamond DAG exceeding the font graph node visit budget must bail out cleanly"
        );

        // Non-contiguous chunks (e.g., `missing-only` skipping pages 1, 2, 4, 5):
        // chunk 1 writes page 3; chunk 2 writes page 6 and must reuse page 3's font.
        let base = blank_target_pdf(6);
        let page3 = word_layer("Third");
        let page6 = word_layer("Sixth");
        let mut combined = base.clone();
        ocr_text_layer_to_source(
            base.as_slice(),
            base.len() as u64,
            br#"{"pages":[{"pageNumber":3,"source":0}]}"#,
            |_| Ok(page3.clone()),
            |revision| {
                combined.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();
        let after_chunk1 = combined.clone();
        ocr_text_layer_to_source(
            after_chunk1.as_slice(),
            after_chunk1.len() as u64,
            br#"{"pages":[{"pageNumber":6,"source":0}]}"#,
            |_| Ok(page6.clone()),
            |revision| {
                combined.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();
        let saved = Document::load_mem(&combined).unwrap();
        assert_eq!(count_font_objects(&saved), (1, 1, 1));
    }

    #[test]
    fn visibility_session_opens_source_once_across_windows_and_matches_one_shot() {
        let base = blank_target_pdf(16);
        let mut combined = base.clone();
        // Add EVB OCR layers to odd pages via the writer so the document exercises
        // both EVB OCR text decoding and blank/non-OCR pages across multiple windows.
        let pages_payload = serde_json::json!({
            "pages": [
                { "pageNumber": 1, "source": 0 },
                { "pageNumber": 5, "source": 1 },
                { "pageNumber": 9, "source": 2 },
                { "pageNumber": 13, "source": 3 },
            ]
        })
        .to_string();
        let sources = [
            word_layer("WindowOne"),
            word_layer("WindowTwo"),
            word_layer("WindowThree"),
            word_layer("WindowFour"),
        ];
        ocr_text_layer_to_source(
            base.as_slice(),
            base.len() as u64,
            pages_payload.as_bytes(),
            |index| Ok(sources[index].clone()),
            |revision| {
                combined.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();

        let all_pages: Vec<u32> = (1..=16).collect();
        let reference: OcrTextVisibilityReport = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                combined.as_slice(),
                combined.len() as u64,
                &all_pages,
                true,
            )
            .unwrap(),
        )
        .unwrap();

        crate::pdf_source::reset_source_pdf_open_count();
        let mut session =
            OcrTextVisibilitySession::open(combined.as_slice(), combined.len() as u64).unwrap();
        assert_eq!(session.source_len(), combined.len() as u64);
        let mut collected = Vec::new();
        for window in all_pages.chunks(4) {
            let report = session.inspect_pages(window, true).unwrap();
            collected.extend(report.pages);
        }
        assert_eq!(
            crate::pdf_source::source_pdf_open_count(),
            1,
            "OcrTextVisibilitySession must open the PDF source graph exactly once across all windows"
        );
        assert_eq!(collected, reference.pages);
    }

    fn blank_target_pdf_classic_xref(page_count: usize) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let page_ids: Vec<ObjectId> = (0..page_count)
            .map(|_| {
                doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => dictionary! {},
                })
            })
            .collect();
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.into_iter().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => page_count as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn blank_target_pdf_xref_stream(page_count: usize) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let page_ids: Vec<ObjectId> = (0..page_count)
            .map(|_| {
                doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => dictionary! {},
                })
            })
            .collect();
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.into_iter().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => page_count as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceStream;
        let mut bytes = Vec::new();
        doc.save_modern(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn batched_ocr_retains_base_across_batches_and_preserves_xref_chain_for_classic_and_xref_stream(
    ) {
        let total_pages = OCR_STREAMING_BATCH_PAGES * 2 + 3; // 3 batches: 64 + 64 + 3
        let page_layers: Vec<Vec<u8>> = (1..=total_pages)
            .map(|page| word_layer(&format!("MultiBatch{page}")))
            .collect();
        let instructions = serde_json::json!({
            "pages": (1..=total_pages)
                .map(|page| serde_json::json!({ "pageNumber": page, "source": page - 1 }))
                .collect::<Vec<_>>()
        })
        .to_string();

        for (label, expect_classic, base) in [
            (
                "classic-xref",
                true,
                blank_target_pdf_classic_xref(total_pages),
            ),
            (
                "xref-stream",
                false,
                blank_target_pdf_xref_stream(total_pages),
            ),
        ] {
            let base_xref = parse_number_after_last_marker(&base, b"startxref").unwrap();
            assert_eq!(
                base[base_xref as usize..].starts_with(b"xref"),
                expect_classic,
                "{label}: base PDF xref format mismatch"
            );
            let mut sink = base.clone();
            let mut batch_boundaries: Vec<(u64, usize)> = Vec::new();

            crate::pdf_source::reset_source_pdf_open_count();
            crate::pdf_source::reset_source_pdf_loaded_object_count();
            let returned_pages = ocr_text_layer_to_source_batched(
                base.as_slice(),
                base.len() as u64,
                instructions.as_bytes(),
                |index| Ok(page_layers[index].clone()),
                |offset, revision| {
                    assert_eq!(
                        offset,
                        sink.len() as u64,
                        "{label}: write_at offset must match committed sink length"
                    );
                    batch_boundaries.push((offset, revision.len()));
                    sink.extend_from_slice(revision);
                    Ok(revision.to_vec())
                },
            )
            .unwrap();
            assert_eq!(returned_pages as usize, total_pages);
            let expected_full_opens = usize::from(!expect_classic);
            assert_eq!(
                crate::pdf_source::source_pdf_open_count(),
                expected_full_opens,
                "{label}: batched OCR must retain one base across all 3 batches (0 full opens on classic-xref, 1 fallback open on ObjStm xref-stream)"
            );
            assert!(
                crate::pdf_source::source_pdf_loaded_object_count() < total_pages * 4,
                "{label}: batched OCR must retain the targeted base across all 3 batches without reloading"
            );
            assert_eq!(batch_boundaries.len(), 3, "{label}: expected 3 batches");

            // Verify every batch's incremental xref chain links cleanly via /Prev back to base_xref,
            // matches the expected classic vs xref-stream format, and every prefix ending at a batch
            // boundary is independently readable.
            let mut expected_prev = base_xref;
            for (batch_idx, &(offset, rev_len)) in batch_boundaries.iter().enumerate() {
                let end = offset as usize + rev_len;
                let revision = &sink[offset as usize..end];
                let prev = parse_number_after_last_marker(revision, b"/Prev")
                    .unwrap_or_else(|| panic!("{label} batch {batch_idx} missing /Prev"));
                assert_eq!(
                    prev, expected_prev,
                    "{label} batch {batch_idx} /Prev must point to prior revision's startxref"
                );
                let startxref = parse_number_after_last_marker(revision, b"startxref")
                    .unwrap_or_else(|| panic!("{label} batch {batch_idx} missing startxref"));
                assert!(
                    startxref >= offset && startxref < end as u64,
                    "{label} batch {batch_idx} startxref out of range"
                );
                assert_eq!(
                    revision[(startxref - offset) as usize..].starts_with(b"xref"),
                    expect_classic,
                    "{label} batch {batch_idx}: emitted xref format mismatch"
                );
                expected_prev = startxref;

                // Each cumulative prefix must open cleanly through both lopdf and SourcePdf.
                let prefix = &sink[..end];
                let reopened = Document::load_mem(prefix).unwrap_or_else(|err| {
                    panic!("{label} batch {batch_idx} prefix invalid: {err}")
                });
                assert_eq!(reopened.get_pages().len(), total_pages);
                SourcePdf::open_strict_verify(prefix, prefix.len() as u64).unwrap_or_else(|err| {
                    panic!("{label} batch {batch_idx} strict verify failed: {err}")
                });
            }

            let saved = Document::load_mem(&sink).unwrap();
            assert_eq!(count_font_objects(&saved), (1, 1, 1), "{label}: font dedup");
            let sample_pages = [
                1u32,
                OCR_STREAMING_BATCH_PAGES as u32,
                (OCR_STREAMING_BATCH_PAGES + 1) as u32,
                (OCR_STREAMING_BATCH_PAGES * 2) as u32,
                total_pages as u32,
            ];
            let report: serde_json::Value = serde_json::from_slice(
                &ocr_text_visibility_from_source(
                    sink.as_slice(),
                    sink.len() as u64,
                    &sample_pages,
                    true,
                )
                .unwrap(),
            )
            .unwrap();
            for (idx, &page_num) in sample_pages.iter().enumerate() {
                assert_eq!(
                    report["pages"][idx]["evbOcrLines"][0]["text"],
                    format!("MultiBatch{page_num}"),
                    "{label}: page {page_num} text mismatch"
                );
            }
        }
    }

    #[test]
    fn batched_ocr_handles_blank_pages_batch_and_fails_cleanly_on_later_batch_and_readback_errors()
    {
        let total_pages = OCR_STREAMING_BATCH_PAGES + 2;
        let base = blank_target_pdf_classic_xref(total_pages);
        let zero_words = zero_word_layer();
        let text_layer = word_layer("AfterEmptyBatch");

        // 1. Batch 1 has blank OCR pages (no OCR content/font added), batch 2 writes text.
        let instructions = serde_json::json!({
            "pages": (1..=total_pages)
                .map(|page| serde_json::json!({ "pageNumber": page, "source": page - 1 }))
                .collect::<Vec<_>>()
        })
        .to_string();
        let mut sink = base.clone();
        let mut writes: Vec<(u64, usize)> = Vec::new();
        ocr_text_layer_to_source_batched(
            base.as_slice(),
            base.len() as u64,
            instructions.as_bytes(),
            |index| {
                if index < OCR_STREAMING_BATCH_PAGES {
                    Ok(zero_words.clone())
                } else {
                    Ok(text_layer.clone())
                }
            },
            |offset, revision| {
                writes.push((offset, revision.len()));
                sink.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].0, base.len() as u64);
        assert_eq!(writes[1].0, base.len() as u64 + writes[0].1 as u64);
        assert!(writes[1].1 > 0);
        SourcePdf::open_strict_verify(sink.as_slice(), sink.len() as u64).unwrap();
        let saved_after_blank = Document::load_mem(&sink).unwrap();
        assert_eq!(count_font_objects(&saved_after_blank), (1, 1, 1));
        let report: serde_json::Value = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                sink.as_slice(),
                sink.len() as u64,
                &[1, total_pages as u32],
                true,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(report["pages"][0]["evbOcrLayer"], false);
        assert_eq!(
            report["pages"][1]["evbOcrLines"][0]["text"],
            "AfterEmptyBatch"
        );

        // 2. Failure during batch 2 page_pdf load leaves batch 1 intact and returns error cleanly.
        let mut sink_load_fail = base.clone();
        let mut batch1_end = 0usize;
        let err = ocr_text_layer_to_source_batched(
            base.as_slice(),
            base.len() as u64,
            instructions.as_bytes(),
            |index| {
                if index == OCR_STREAMING_BATCH_PAGES {
                    Err(domain_error(
                        NativeErrorCode::Io,
                        "simulated batch-2 page load failure",
                    ))
                } else {
                    Ok(text_layer.clone())
                }
            },
            |offset, revision| {
                assert_eq!(offset, sink_load_fail.len() as u64);
                sink_load_fail.extend_from_slice(revision);
                batch1_end = sink_load_fail.len();
                Ok(revision.to_vec())
            },
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("simulated batch-2 page load failure"));
        assert!(batch1_end > base.len());
        SourcePdf::open_strict_verify(sink_load_fail.as_slice(), sink_load_fail.len() as u64)
            .unwrap();

        // 3. Failure during batch 2 write_at returns error cleanly without advancing state.
        let mut sink_write_fail = base.clone();
        let mut write_calls = 0usize;
        let err = ocr_text_layer_to_source_batched(
            base.as_slice(),
            base.len() as u64,
            instructions.as_bytes(),
            |_| Ok(text_layer.clone()),
            |offset, revision| {
                write_calls += 1;
                if write_calls == 2 {
                    return Err(domain_error(
                        NativeErrorCode::Io,
                        "simulated batch-2 write failure",
                    ));
                }
                assert_eq!(offset, sink_write_fail.len() as u64);
                sink_write_fail.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("simulated batch-2 write failure"));
        assert_eq!(write_calls, 2);
        SourcePdf::open_strict_verify(sink_write_fail.as_slice(), sink_write_fail.len() as u64)
            .unwrap();

        // 4. Corrupted readback on batch 2 fails validate_incremental_append_bytes cleanly.
        let mut sink_corrupt_readback = base.clone();
        let mut readback_calls = 0usize;
        let err = ocr_text_layer_to_source_batched(
            base.as_slice(),
            base.len() as u64,
            instructions.as_bytes(),
            |_| Ok(text_layer.clone()),
            |offset, revision| {
                readback_calls += 1;
                assert_eq!(offset, sink_corrupt_readback.len() as u64);
                if readback_calls == 2 {
                    return Ok(b"corrupted-readback-without-eof".to_vec());
                }
                sink_corrupt_readback.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("EOF") || err.to_string().contains("readback"),
            "unexpected readback error: {err}"
        );
        assert_eq!(readback_calls, 2);

        // 5. Same-length body corruption in batch 1 readback (which still has valid headers,
        // offsets, /Prev, and %%EOF) must be caught before advancing retained state to batch 2.
        let mut same_len_calls = 0usize;
        let err = ocr_text_layer_to_source_batched(
            base.as_slice(),
            base.len() as u64,
            instructions.as_bytes(),
            |_| Ok(text_layer.clone()),
            |_offset, revision| {
                same_len_calls += 1;
                let mut mutated = revision.to_vec();
                let pos = mutated
                    .windows(b"/Type/Page".len())
                    .position(|window| window == b"/Type/Page")
                    .expect("batch 1 must serialize a /Type/Page dictionary");
                mutated[pos..pos + b"/Type/Page".len()].copy_from_slice(b"/Type/Null");
                Ok(mutated)
            },
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("readback bytes do not match written revision"),
            "unexpected same-length corruption error: {err}"
        );
        assert_eq!(
            same_len_calls, 1,
            "same-length readback corruption in batch 1 must stop before batch 2"
        );
    }

    /// One page of `width` x `height` points, the size of the rasters the
    /// tests below write, so their text space is the raster's pixels.
    fn blank_page_pdf(width: i64, height: i64) -> Vec<u8> {
        let mut document = Document::load_mem(&blank_target_pdf(1)).unwrap();
        let page = document.get_pages()[&1];
        document.get_dictionary_mut(page).unwrap().set(
            "MediaBox",
            vec![0.into(), 0.into(), width.into(), height.into()],
        );
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    /// `base` with `layers` written, each `(page number, serialized layer)`.
    fn write_layers(base: &[u8], layers: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let instructions = serde_json::json!({
            "pages": layers
                .iter()
                .enumerate()
                .map(|(index, (page, _))| serde_json::json!({"pageNumber": page, "source": index}))
                .collect::<Vec<_>>(),
        })
        .to_string();
        let mut saved = base.to_vec();
        ocr_text_layer_to_source(
            base,
            base.len() as u64,
            instructions.as_bytes(),
            |index| Ok(layers[index].1.clone()),
            |revision| {
                saved.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();
        saved
    }

    fn bytes_of(layer: &serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(layer).unwrap()
    }

    /// The operations of the EVB layer `page` draws first.
    fn layer_on(saved: &[u8], page: u32) -> Vec<ContentOperation> {
        let document = Document::load_mem(saved).unwrap();
        let page_id = document.get_pages()[&page];
        let first = document.get_page_contents(page_id)[0];
        let bytes = document
            .get_object(first)
            .unwrap()
            .as_stream()
            .unwrap()
            .decompressed_content()
            .unwrap();
        assert!(is_evb_ocr_layer_stream(&bytes));
        parse_content(&bytes).unwrap().unwrap().operations
    }

    fn number(operation: &ContentOperation, index: usize) -> f64 {
        object_to_f64(&operation.operands[index]).unwrap()
    }

    fn six(operation: &ContentOperation) -> [f64; 6] {
        std::array::from_fn(|index| number(operation, index))
    }

    /// One word as the layer draws it: its font resource name, nominal size,
    /// nominal horizontal scaling, the text matrix and effective `(Tf, Tz)` of
    /// each show, the 16-bit codes it shows, and any word-scoped `/ActualText`.
    #[derive(Debug)]
    struct DrawnWord {
        font: Vec<u8>,
        size: f64,
        scale: f64,
        matrices: Vec<[f64; 6]>,
        show_states: Vec<(f64, f64)>,
        codes: Vec<u16>,
        /// Sizes of the `Tf` steps that start a PDF.js run inside the word.
        steps: usize,
        actual_text: Option<String>,
        trailing_space_outside_span: bool,
    }

    impl DrawnWord {
        fn text(&self) -> String {
            String::from_utf16(&self.codes).unwrap()
        }

        fn decoded_text(&self, companion_maps: &HashMap<Vec<u8>, HashMap<u16, char>>) -> String {
            if let Some(map) = companion_maps.get(&self.font) {
                self.codes
                    .iter()
                    .map(|cid| *map.get(cid).expect("known companion CID"))
                    .collect()
            } else {
                self.text()
            }
        }

        /// Where the word's glyph box lies in text space: the box from its
        /// first show along the run, from the font's descent to its ascent.
        fn glyph_box_with_maps(
            &self,
            companion_maps: &HashMap<Vec<u8>, HashMap<u16, char>>,
        ) -> [(f64, f64); 4] {
            let [a, b, c, d, e, f] = self.matrices[0];
            let has_trailing_space = if let Some(map) = companion_maps.get(&self.font) {
                self.codes
                    .last()
                    .and_then(|cid| map.get(cid))
                    .is_some_and(|ch| *ch == ' ')
            } else {
                self.codes.last() == Some(&0x20)
            };
            let codes = self.codes.len() - usize::from(has_trailing_space);
            let length = codes as f64 * OCR_FONT_ADVANCE / 1000.0 * self.size * self.scale / 100.0;
            let (low, high) = (
                OCR_FONT_DESCENT * self.size / 1000.0,
                OCR_FONT_ASCENT * self.size / 1000.0,
            );
            [
                (e + c * low, f + d * low),
                (e + c * high, f + d * high),
                (e + a * length + c * low, f + b * length + d * low),
                (e + a * length + c * high, f + b * length + d * high),
            ]
        }

        fn glyph_box(&self) -> [(f64, f64); 4] {
            self.glyph_box_with_maps(&HashMap::new())
        }
    }

    fn page_companion_maps(saved: &[u8], page: u32) -> HashMap<Vec<u8>, HashMap<u16, char>> {
        let document = Document::load_mem(saved).unwrap();
        let page_id = document.get_pages()[&page];
        let mut maps = HashMap::new();
        for (name, font) in page_fonts(&document, page_id).unwrap() {
            let Some(dict) = document.resolved(&font).ok().and_then(|o| o.as_dict().ok()) else {
                continue;
            };
            if !dict.has(OCR_COMPANION_FONT_KEY) {
                continue;
            }
            let to_unicode = dict.get(b"ToUnicode").unwrap().as_reference().unwrap();
            let bytes = document
                .get_object(to_unicode)
                .unwrap()
                .as_stream()
                .unwrap()
                .decompressed_content()
                .unwrap_or_else(|_| {
                    document
                        .get_object(to_unicode)
                        .unwrap()
                        .as_stream()
                        .unwrap()
                        .content
                        .clone()
                });
            maps.insert(name, parse_companion_to_unicode(&bytes).unwrap());
        }
        maps
    }

    fn decode_actual_text_bom(bytes: &[u8]) -> String {
        assert!(bytes.len() >= 2 && bytes.len().is_multiple_of(2));
        assert_eq!(
            &bytes[..2],
            &[0xFE, 0xFF],
            "ActualText must carry UTF-16BE BOM"
        );
        let units = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        String::from_utf16(&units).unwrap()
    }

    fn drawn_words(operations: &[ContentOperation]) -> Vec<DrawnWord> {
        let mut words: Vec<DrawnWord> = Vec::new();
        let mut current_size = 0.0f64;
        let mut current_scale = 100.0f64;
        let mut in_span = false;
        let mut after_span_emc = false;
        for (index, operation) in operations.iter().enumerate() {
            match operation.operator.as_str() {
                "BDC" => {
                    in_span = true;
                    after_span_emc = false;
                    let dict = operation.operands[1].as_dict().unwrap();
                    assert_eq!(
                        dict.get(OCR_WORD_SPAN_PROPERTY)
                            .and_then(Object::as_bool)
                            .ok(),
                        Some(true)
                    );
                    let Object::String(bytes, _) = dict.get(b"ActualText").unwrap() else {
                        panic!("ActualText must be a string");
                    };
                    words.last_mut().unwrap().actual_text = Some(decode_actual_text_bom(bytes));
                }
                "EMC" => {
                    in_span = false;
                    after_span_emc = true;
                }
                "Tf" => {
                    current_size = number(operation, 1);
                    let next = operations.get(index + 1).map(|op| op.operator.as_str());
                    let next_next = operations.get(index + 2).map(|op| op.operator.as_str());
                    if next == Some("Tm")
                        || (next == Some("Tz")
                            && next_next == Some("Tm")
                            && (in_span || after_span_emc))
                    {
                        words.last_mut().unwrap().steps += 1;
                    }
                }
                "Tz" => {
                    current_scale = number(operation, 0);
                    let next = operations.get(index + 1).map(|op| op.operator.as_str());
                    let next_next = operations.get(index + 2).map(|op| op.operator.as_str());
                    let is_restore = matches!(next, Some("T*" | "ET") | None)
                        || (next == Some("Tf") && next_next == Some("Tz"));
                    let is_intra_word = in_span || (after_span_emc && next == Some("Tm"));
                    if !is_restore && !is_intra_word {
                        after_span_emc = false;
                        let tf = &operations[index - 1];
                        words.push(DrawnWord {
                            font: tf.operands[0].as_name().unwrap().to_vec(),
                            size: number(tf, 1),
                            scale: current_scale,
                            matrices: Vec::new(),
                            show_states: Vec::new(),
                            codes: Vec::new(),
                            steps: 0,
                            actual_text: None,
                            trailing_space_outside_span: false,
                        });
                    }
                }
                "Tm" => words.last_mut().unwrap().matrices.push(six(operation)),
                "TJ" | "Tj" => {
                    let word = words.last_mut().unwrap();
                    word.show_states.push((current_size, current_scale));
                    if after_span_emc {
                        word.trailing_space_outside_span = true;
                        after_span_emc = false;
                    }
                    let strings = match &operation.operands[0] {
                        Object::Array(values) => values.clone(),
                        value => vec![value.clone()],
                    };
                    for value in strings {
                        if let Object::String(bytes, _) = value {
                            word.codes.extend(
                                bytes
                                    .chunks_exact(2)
                                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]])),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        words
    }

    fn bounds(points: &[(f64, f64)]) -> [f64; 4] {
        points.iter().fold(
            [f64::MAX, f64::MAX, f64::MIN, f64::MIN],
            |[x1, y1, x2, y2], (x, y)| [x1.min(*x), y1.min(*y), x2.max(*x), y2.max(*y)],
        )
    }

    fn assert_bounds(actual: [f64; 4], expected: [f64; 4], tolerance: f64, label: &str) {
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| (actual - expected).abs() <= tolerance),
            "{label}: {actual:?} != {expected:?}"
        );
    }

    /// A word's raster box `[left, top, right, bottom]` in the layer's text space.
    fn text_space_box(bbox: [f64; 4], raster_height: f64) -> [f64; 4] {
        [
            bbox[0],
            raster_height - bbox[3],
            bbox[2],
            raster_height - bbox[1],
        ]
    }

    fn visibility_lines(saved: &[u8], pages: &[u32]) -> Vec<Vec<(u32, String, f64, f64)>> {
        let report: OcrTextVisibilityReport = serde_json::from_slice(
            &ocr_text_visibility_from_source(saved, saved.len() as u64, pages, true).unwrap(),
        )
        .unwrap();
        report
            .pages
            .into_iter()
            .map(|page| {
                page.evb_ocr_lines
                    .unwrap_or_default()
                    .into_iter()
                    .map(|line| (line.block, line.text, line.left, line.right))
                    .collect()
            })
            .collect()
    }

    const LEGACY_LAYERS: &[u8] = include_bytes!("../tests/fixtures/ocr/legacy-tesseract-layer.pdf");

    fn page_font_entries(document: &Document, page: u32) -> Vec<(Vec<u8>, ObjectId)> {
        page_fonts(document, document.get_pages()[&page])
            .unwrap()
            .into_iter()
            .map(|(name, font)| (name, font.as_reference().unwrap()))
            .collect()
    }

    #[test]
    fn writes_tesseracts_own_font_graph_from_its_pinned_bytes() {
        use sha2::{Digest, Sha256};
        assert_eq!(
            Sha256::digest(TESSERACT_PDF_TTF)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            "c7845420925a23d88ed830a63957b8af85a66a8daf8d9fc90e843673b2ef1a59",
        );
        let map = Stream::new(
            dictionary! { "Filter" => "FlateDecode" },
            TESSERACT_CID_TO_GID_MAP.to_vec(),
        )
        .decompressed_content()
        .unwrap();
        assert_eq!(map.len(), 2 << 16);
        assert!(map.chunks_exact(2).all(|glyph| glyph == [0, 1]));
        // The fixture's layers were copied from Tesseract 5.5.3's own page
        // PDFs (the pinned WASM engine) by the writer this one replaces.
        let legacy = Document::load_mem(LEGACY_LAYERS).unwrap();
        let fonts = page_font_entries(&legacy, 1);
        assert_eq!(fonts.len(), 1);
        assert_eq!(
            font_graph_fingerprint(&legacy, None, &Object::Reference(fonts[0].1)),
            Some(tesseract_font_fingerprint())
        );
    }

    #[test]
    fn one_font_object_serves_legacy_and_direct_written_layers() {
        let before = Document::load_mem(LEGACY_LAYERS).unwrap();
        let (legacy_name, legacy_font) = page_font_entries(&before, 1)[0].clone();
        assert_eq!(legacy_name, b"EVBOcr_f_0_0");
        assert_eq!(count_font_objects(&before), (1, 1, 1));
        let new_words = |words: Vec<TestWord>| {
            let mut layer = layer_json(&[upright(words)]);
            layer["rasterWidthPx"] = 1700.into();
            layer["rasterHeightPx"] = 380.into();
            bytes_of(&layer)
        };
        // Page 1 replaces its legacy layer; page 3 had none.
        let saved = write_layers(
            LEGACY_LAYERS,
            &[
                (
                    1,
                    new_words(vec![("Replaced", [80.0, 90.0, 400.0, 140.0], "ltr")]),
                ),
                (
                    3,
                    new_words(vec![("Added", [80.0, 90.0, 300.0, 140.0], "ltr")]),
                ),
            ],
        );
        let after = Document::load_mem(&saved).unwrap();
        assert_eq!(count_font_objects(&after), (1, 1, 1));
        for page in [1, 2, 3] {
            assert_eq!(
                page_font_entries(&after, page),
                vec![(legacy_name.clone(), legacy_font)],
                "page {page}"
            );
        }
        let lines = visibility_lines(&saved, &[1, 2, 3]);
        assert_eq!(
            lines[0]
                .iter()
                .map(|line| line.1.as_str())
                .collect::<Vec<_>>(),
            ["Replaced"]
        );
        assert_eq!(lines[1].len(), 1, "the legacy Hebrew layer stays readable");
        assert!(lines[1][0].1.starts_with("שלום עולם"), "{:?}", lines[1]);
        assert!(
            lines[1][0].2 > lines[1][0].3,
            "a right-to-left line starts right of its end"
        );
        assert_eq!(
            lines[2]
                .iter()
                .map(|line| line.1.as_str())
                .collect::<Vec<_>>(),
            ["Added"]
        );
        // The legacy layer of page 1, which used the font, is gone whole.
        assert_eq!(
            Document::load_mem(&saved)
                .unwrap()
                .get_page_contents(after.get_pages()[&1])
                .len(),
            2
        );

        // A blank document's first layer adds the font once, and a later
        // revision reuses it.
        let blank = blank_target_pdf(3);
        let first = write_layers(&blank, &[(2, word_layer("One"))]);
        let second = write_layers(&first, &[(3, word_layer("Two")), (2, word_layer("Again"))]);
        let document = Document::load_mem(&second).unwrap();
        assert_eq!(count_font_objects(&document), (1, 1, 1));
        assert_eq!(
            page_font_entries(&document, 2),
            page_font_entries(&document, 3)
        );
        assert_eq!(page_font_entries(&document, 2)[0].0, b"EVBOcr_f_0_0");
    }

    #[test]
    fn reads_the_lines_of_legacy_and_direct_written_layers() {
        let legacy = visibility_lines(LEGACY_LAYERS, &[1, 2]);
        assert_eq!(
            legacy[0]
                .iter()
                .map(|line| (line.0, line.1.as_str()))
                .collect::<Vec<_>>(),
            [
                (0, "Legacy layer words stay searchable"),
                (1, "Second line of the legacy page")
            ]
        );
        let layer = serde_json::json!({
            "rasterWidthPx": 600, "rasterHeightPx": 400,
            "blocks": [
                {"lines": [
                    {"bbox": [10, 10, 200, 40], "direction": "ltr", "words": [
                        {"text": "First", "bbox": [10, 10, 90, 40], "direction": "ltr", "spaceAfter": true},
                        {"text": "line", "bbox": [100, 10, 200, 40], "direction": "ltr", "spaceAfter": true},
                    ]},
                    {"bbox": [10, 50, 200, 80], "direction": "ltr", "words": [
                        {"text": "Second", "bbox": [10, 50, 200, 80], "direction": "ltr", "spaceAfter": true},
                    ]},
                ]},
                {"lines": [{"bbox": [300, 10, 500, 40], "direction": "ltr", "words": [
                    {"text": "Aside", "bbox": [300, 10, 500, 40], "direction": "ltr", "spaceAfter": false},
                ]}]},
            ],
        });
        let saved = write_layers(&blank_page_pdf(600, 400), &[(1, bytes_of(&layer))]);
        let lines = visibility_lines(&saved, &[1]).remove(0);
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.0, line.1.as_str()))
                .collect::<Vec<_>>(),
            [(0, "First line"), (0, "Second"), (1, "Aside")]
        );
        assert!(
            lines[0].2 < lines[0].3,
            "a left-to-right line starts left of its end"
        );
        let operations = layer_on(&saved, 1);
        let operators = operations
            .iter()
            .map(|operation| operation.operator.as_str())
            .filter(|operator| matches!(*operator, "BT" | "ET" | "T*" | "Tr" | "q" | "Q" | "cm"))
            .collect::<Vec<_>>();
        assert_eq!(
            operators,
            ["q", "cm", "BT", "Tr", "T*", "ET", "BT", "Tr", "ET", "Q"]
        );
        assert!(operations
            .iter()
            .filter(|operation| operation.operator == "Tr")
            .all(|operation| number(operation, 0) == 3.0));
    }

    #[test]
    fn tz_stretches_each_utf16_code_over_the_word_box() {
        let words: Vec<TestWord> = vec![
            ("abc", [10.0, 20.0, 70.0, 40.0], "ltr"),
            ("e\u{301}te\u{301}", [80.0, 20.0, 150.0, 40.0], "ltr"),
            ("😀x", [160.0, 20.0, 200.0, 40.0], "ltr"),
            ("𐌰𐌱𐌲", [210.0, 20.0, 290.0, 40.0], "ltr"),
            ("𝑥𝑦", [300.0, 20.0, 330.0, 40.0], "ltr"),
            ("שָׁלוֹם", [340.0, 20.0, 420.0, 40.0], "rtl"),
            ("مرحبا", [430.0, 20.0, 520.0, 40.0], "rtl"),
            ("١٢٣", [530.0, 20.0, 590.0, 40.0], "rtl"),
        ];
        let saved = write_layers(
            &blank_page_pdf(600, 400),
            &[(1, bytes_of(&layer_json(&[upright(words.clone())])))],
        );
        let companion_maps = page_companion_maps(&saved, 1);
        let drawn = drawn_words(&layer_on(&saved, 1));
        assert_eq!(drawn.len(), words.len());
        for ((text, bbox, _), word) in words.iter().zip(&drawn) {
            let is_astral = word_has_astral(text);
            assert_eq!(
                companion_maps.contains_key(&word.font),
                is_astral,
                "{text}: BMP words keep legacy font; astral words use companion"
            );
            // The run holds every emitted code (1 UTF-16 code per BMP char, 1 CID per astral-word scalar)
            // excluding the trailing space, in logical order.
            assert_eq!(word.decoded_text(&companion_maps), format!("{text} "));
            let emitted_count = if is_astral {
                text.chars().count() as f64
            } else {
                text.encode_utf16().count() as f64
            };
            let run = emitted_count * OCR_FONT_ADVANCE / 1000.0 * word.size * word.scale / 100.0;
            assert!(
                ((run - (bbox[2] - bbox[0])) / (bbox[2] - bbox[0])).abs() < 1e-5,
                "{text}: run {run} over a box {} wide",
                bbox[2] - bbox[0]
            );
            assert_bounds(
                bounds(&word.glyph_box_with_maps(&companion_maps)),
                text_space_box(*bbox, 400.0),
                1e-3,
                text,
            );
        }
    }

    #[test]
    fn right_to_left_words_run_one_code_at_a_time_from_their_right_edge() {
        let line: Vec<TestWord> = vec![
            ("שָׁלוֹם", [400.0, 20.0, 520.0, 60.0], "rtl"),
            ("PDF", [300.0, 25.0, 380.0, 60.0], "ltr"),
            ("עולם", [180.0, 20.0, 280.0, 60.0], "rtl"),
        ];
        let saved = write_layers(
            &blank_page_pdf(600, 400),
            &[(1, bytes_of(&layer_json(&[upright(line.clone())])))],
        );
        let drawn = drawn_words(&layer_on(&saved, 1));
        // A pointed Hebrew word: a show per code, mirrored, from the box's right
        // edge leftwards; a PDF.js run per letter and space, not per point.
        let pointed = &drawn[0];
        let codes = "שָׁלוֹם ".encode_utf16().collect::<Vec<_>>();
        assert_eq!(pointed.codes, codes);
        assert_eq!(pointed.matrices.len(), codes.len());
        assert_eq!(pointed.steps, "שלום ".chars().count());
        assert!(pointed
            .matrices
            .iter()
            .all(|matrix| matrix[0] == -1.0 && matrix[3] == 1.0));
        assert!((pointed.matrices[0][4] - 520.0).abs() < 1e-3);
        assert!(pointed
            .matrices
            .windows(2)
            .all(|pair| pair[1][4] < pair[0][4]));
        // A left-to-right word inside the line is one upright show.
        assert_eq!(drawn[1].matrices.len(), 1);
        assert_eq!(drawn[1].matrices[0][0], 1.0);
        assert_eq!(drawn[1].steps, 0);
        let lines = visibility_lines(&saved, &[1]).remove(0);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].1, "שָׁלוֹם PDF עולם");
        assert!(lines[0].2 > lines[0].3);
    }

    #[test]
    fn writes_each_words_text_as_recognized_whatever_its_script() {
        // Recognition owns its text, the Greek micro sign included; the writer
        // rewrites nothing across the page.
        let line: Vec<TestWord> = vec![
            ("10", [10.0, 20.0, 40.0, 40.0], "ltr"),
            ("µm", [50.0, 20.0, 90.0, 40.0], "ltr"),
            ("μέτρα", [100.0, 20.0, 200.0, 40.0], "ltr"),
        ];
        let saved = write_layers(
            &blank_page_pdf(600, 400),
            &[(1, bytes_of(&layer_json(&[upright(line)])))],
        );
        assert_eq!(visibility_lines(&saved, &[1])[0][0].1, "10 µm μέτρα");
    }

    /// The page bounds of the words of `layer` written on `page`.
    fn page_bounds_of_words(saved: &[u8], page: u32) -> Vec<[f64; 4]> {
        let operations = layer_on(saved, page);
        let cm = six(operations
            .iter()
            .find(|operation| operation.operator == "cm")
            .unwrap());
        drawn_words(&operations)
            .iter()
            .map(|word| bounds(&word.glyph_box().map(|(x, y)| apply(cm, x, y))))
            .collect()
    }

    #[test]
    fn places_words_on_turned_cropped_and_scaled_pages() {
        // The view is the 200 x 150 CropBox at (10, 20); `/UserUnit` scales the
        // page on paper, not the raster rendered from its view. The raster is
        // the displayed page at 2 px per unit; the word sits at its top-left
        // corner, 40 x 10 px.
        for (rotation, expected) in [
            (0, [10.0, 165.0, 30.0, 170.0]),
            (90, [10.0, 20.0, 15.0, 40.0]),
            (180, [190.0, 20.0, 210.0, 25.0]),
            (270, [205.0, 150.0, 210.0, 170.0]),
        ] {
            let mut document = Document::with_version("1.6");
            let pages_id = document.new_object_id();
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 300.into(), 200.into()],
                "CropBox" => vec![10.into(), 20.into(), 210.into(), 170.into()],
                "Rotate" => rotation,
                "UserUnit" => 2,
                "Resources" => dictionary! {},
            });
            document.objects.insert(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 }
                    .into(),
            );
            let catalog =
                document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            document.trailer.set("Root", catalog);
            let mut base = Vec::new();
            document.save_to(&mut base).unwrap();
            let (width, height) = if rotation % 180 == 0 {
                (400, 300)
            } else {
                (300, 400)
            };
            let mut layer = layer_json(&[upright(vec![("Corner", [0.0, 0.0, 40.0, 10.0], "ltr")])]);
            layer["rasterWidthPx"] = width.into();
            layer["rasterHeightPx"] = height.into();
            let saved = write_layers(&base, &[(1, bytes_of(&layer))]);
            // The layer draws in the displayed page's points: its `cm` turns
            // and offsets but never scales, since PDF.js measures a combining
            // mark's advance without it.
            let operations = layer_on(&saved, 1);
            let cm = six(operations
                .iter()
                .find(|operation| operation.operator == "cm")
                .unwrap());
            assert!(
                ((cm[0] * cm[3] - cm[1] * cm[2]).abs() - 1.0).abs() < 1e-9,
                "rotation {rotation}: {cm:?}"
            );
            assert_bounds(
                page_bounds_of_words(&saved, 1)[0],
                expected,
                1e-3,
                &format!("rotation {rotation}"),
            );
        }
    }

    #[test]
    fn turns_only_lines_with_a_text_angle() {
        let cases: Vec<(&str, TestLine, (f64, f64))> = vec![
            (
                "upright",
                upright(vec![("level", [100.0, 50.0, 300.0, 90.0], "ltr")]),
                (1.0, 0.0),
            ),
            (
                "flat baseline",
                (
                    serde_json::json!({"slope": 0, "intercept": -5}),
                    serde_json::Value::Null,
                    vec![("level", [100.0, 50.0, 300.0, 90.0], "ltr")],
                ),
                (1.0, 0.0),
            ),
            (
                "turned left",
                (
                    serde_json::Value::Null,
                    90.into(),
                    vec![("upward", [100.0, 50.0, 140.0, 250.0], "ltr")],
                ),
                (0.0, 1.0),
            ),
            (
                "turned right",
                (
                    serde_json::Value::Null,
                    270.into(),
                    vec![("downward", [100.0, 50.0, 140.0, 250.0], "ltr")],
                ),
                (0.0, -1.0),
            ),
            (
                "upside down",
                (
                    serde_json::Value::Null,
                    180.into(),
                    vec![("inverted", [100.0, 50.0, 300.0, 90.0], "ltr")],
                ),
                (-1.0, 0.0),
            ),
            (
                // A baseline's slope is Tesseract's fit to the line's ink:
                // its words stay upright, each filling its box.
                "upright skewed",
                (
                    serde_json::json!({"slope": 0.05, "intercept": -4}),
                    serde_json::Value::Null,
                    vec![("askew", [100.0, 50.0, 400.0, 100.0], "ltr")],
                ),
                (1.0, 0.0),
            ),
            (
                // A run 200 long and 40 high, turned 30 degrees, fills this box.
                "turned thirty degrees",
                (
                    serde_json::Value::Null,
                    30.into(),
                    vec![(
                        "slanted",
                        [
                            100.0,
                            50.0,
                            100.0
                                + 200.0 * 30f64.to_radians().cos()
                                + 40.0 * 30f64.to_radians().sin(),
                            50.0 + 200.0 * 30f64.to_radians().sin()
                                + 40.0 * 30f64.to_radians().cos(),
                        ],
                        "ltr",
                    )],
                ),
                (30f64.to_radians().cos(), 30f64.to_radians().sin()),
            ),
        ];
        for (label, line, (cos, sin)) in cases {
            let bbox = line.2[0].1;
            let saved = write_layers(
                &blank_page_pdf(600, 400),
                &[(1, bytes_of(&layer_json(&[line])))],
            );
            let word = drawn_words(&layer_on(&saved, 1)).remove(0);
            let [a, b, c, d, _, _] = word.matrices[0];
            assert!(
                (a - cos).abs() < 1e-6
                    && (b - sin).abs() < 1e-6
                    && (c + sin).abs() < 1e-6
                    && (d - cos).abs() < 1e-6,
                "{label}: {:?}",
                word.matrices[0]
            );
            if label.contains("upright") || label.contains("flat") {
                // Exactly axis-aligned, as earlier layers drew upright lines.
                assert_eq!([a, b, c, d], [1.0, 0.0, 0.0, 1.0], "{label}");
            }
            // The turned glyph box fills the word's box.
            assert_bounds(
                bounds(&word.glyph_box()),
                text_space_box(bbox, 400.0),
                1e-3,
                label,
            );
        }
    }

    #[test]
    fn maps_words_through_the_preprocessing_inverse() {
        // Preprocessing moved the raster's pixels 10 right and 20 down, then
        // turned them 2 degrees; the inverse maps them back. The page shows
        // the 600 x 400 raster at one point per pixel.
        let (sin, cos) = (-2f64).to_radians().sin_cos();
        let inverse = [cos, sin, -sin, cos, -10.0, -20.0];
        let bbox = [100.0, 100.0, 150.0, 120.0];
        let mut layer = layer_json(&[upright(vec![("moved", bbox, "ltr")])]);
        layer["preprocessInverse"] = serde_json::json!(inverse);
        let mut document = Document::load_mem(&blank_target_pdf(1)).unwrap();
        let page = document.get_pages()[&1];
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("MediaBox", vec![0.into(), 0.into(), 600.into(), 400.into()]);
        let mut base = Vec::new();
        document.save_to(&mut base).unwrap();
        let saved = write_layers(&base, &[(1, bytes_of(&layer))]);
        let rendered = [
            (bbox[0], bbox[1]),
            (bbox[2], bbox[1]),
            (bbox[0], bbox[3]),
            (bbox[2], bbox[3]),
        ]
        .map(|(x, y)| {
            let (x, y) = apply(inverse, x, y);
            (x, 400.0 - y)
        });
        assert_bounds(
            page_bounds_of_words(&saved, 1)[0],
            bounds(&rendered),
            1e-3,
            "inverse",
        );
    }

    #[test]
    fn a_page_read_without_words_keeps_its_layer() {
        let before = Document::load_mem(LEGACY_LAYERS).unwrap();
        let contents = |document: &Document, page: u32| {
            document.get_page_contents(document.get_pages()[&page])
        };
        let zero_words = |height: i64| -> Vec<u8> {
            serde_json::to_vec(
                &serde_json::json!({"rasterWidthPx": 1700, "rasterHeightPx": height, "blocks": []}),
            )
            .unwrap()
        };
        let saved = write_layers(
            LEGACY_LAYERS,
            &[
                (1, zero_words(380)),
                (
                    3,
                    bytes_of(&{
                        let mut layer = layer_json(&[upright(vec![(
                            "Third",
                            [80.0, 90.0, 300.0, 140.0],
                            "ltr",
                        )])]);
                        layer["rasterWidthPx"] = 1700.into();
                        layer["rasterHeightPx"] = 380.into();
                        layer
                    }),
                ),
            ],
        );
        let after = Document::load_mem(&saved).unwrap();
        assert_eq!(contents(&after, 1), contents(&before, 1));
        assert_eq!(
            visibility_lines(&saved, &[1]),
            visibility_lines(LEGACY_LAYERS, &[1])
        );
        assert_eq!(visibility_lines(&saved, &[3])[0][0].1, "Third");
        // A request of pages read without words changes no page.
        let unchanged = write_layers(LEGACY_LAYERS, &[(1, zero_words(380)), (2, zero_words(270))]);
        let document = Document::load_mem(&unchanged).unwrap();
        for page in [1, 2, 3] {
            assert_eq!(contents(&document, page), contents(&before, page));
        }
        assert_eq!(
            visibility_lines(&unchanged, &[1, 2]),
            visibility_lines(LEGACY_LAYERS, &[1, 2])
        );
    }

    #[test]
    fn structured_layer_matches_the_shared_protocol_fixture() {
        let source = include_str!("../../protocol-fixtures/pdf-page-ops-ocr-structured-layer.json");
        let layer = parse_ocr_page_layer(source.as_bytes(), "fixture").unwrap();
        // JSON numbers compare by value: TypeScript writes `250` for 250.0.
        fn numbers_as_reals(value: serde_json::Value) -> serde_json::Value {
            match value {
                serde_json::Value::Number(number) => serde_json::json!(number.as_f64().unwrap()),
                serde_json::Value::Array(items) => {
                    items.into_iter().map(numbers_as_reals).collect()
                }
                serde_json::Value::Object(entries) => entries
                    .into_iter()
                    .map(|(key, value)| (key, numbers_as_reals(value)))
                    .collect(),
                other => other,
            }
        }
        assert_eq!(
            serde_json::to_value(&layer).unwrap(),
            numbers_as_reals(serde_json::from_str(source).unwrap())
        );
        assert_eq!(layer.blocks[0].lines[1].text_angle, Some(90.0));
        assert_eq!(
            layer.blocks[1].lines[0].words[0].direction,
            OcrTextDirection::Rtl
        );
    }

    /// The layer the shared case fixture's `case` describes, as bytes.
    fn shared_fixture_case(base: &serde_json::Value, case: &serde_json::Value) -> Vec<u8> {
        const MARKER: &str = "__EVB_SHARED_CASE_EDIT__";
        let hex = |text: &str| -> Vec<u8> {
            (0..text.len())
                .step_by(2)
                .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
                .collect()
        };
        let mut layer = base.clone();
        let mut edit = None;
        if let Some(path) = case.get("path").and_then(serde_json::Value::as_array) {
            let (key, parents) = path.split_last().unwrap();
            let parent = parents.iter().fold(&mut layer, |value, step| match step {
                serde_json::Value::Number(index) => &mut value[index.as_u64().unwrap() as usize],
                step => &mut value[step.as_str().unwrap()],
            });
            let replacement = if case.get("omit").is_some() {
                None
            } else if let Some(count) = case.get("repeat").and_then(serde_json::Value::as_u64) {
                let item = match key {
                    serde_json::Value::Number(index) => &parent[index.as_u64().unwrap() as usize],
                    key => &parent[key.as_str().unwrap()],
                }[0]
                .clone();
                Some(serde_json::Value::Array(vec![item; count as usize]))
            } else {
                edit = Some(if let Some(source) = case.get("valueSource") {
                    source.as_str().unwrap().as_bytes().to_vec()
                } else if let Some(bytes) = case.get("valueHex") {
                    hex(bytes.as_str().unwrap())
                } else {
                    serde_json::to_vec(&case["value"]).unwrap()
                });
                Some(MARKER.into())
            };
            match (key, replacement) {
                (serde_json::Value::Number(index), Some(value)) => {
                    parent[index.as_u64().unwrap() as usize] = value;
                }
                (key, Some(value)) => {
                    parent[key.as_str().unwrap()] = value;
                }
                (key, None) => {
                    parent
                        .as_object_mut()
                        .unwrap()
                        .remove(key.as_str().unwrap());
                }
            }
        }
        let mut bytes = serde_json::to_vec(&layer).unwrap();
        if let Some(edit) = edit {
            let marker = format!("\"{MARKER}\"");
            let at = bytes
                .windows(marker.len())
                .position(|window| window == marker.as_bytes())
                .unwrap();
            bytes.splice(at..at + marker.len(), edit);
        }
        if let Some(prefix) = case.get("prefixHex") {
            bytes.splice(0..0, hex(prefix.as_str().unwrap()));
        }
        bytes
    }

    #[test]
    fn structured_layer_cases_match_the_shared_protocol_fixture() {
        let base: serde_json::Value = serde_json::from_str(include_str!(
            "../../protocol-fixtures/pdf-page-ops-ocr-structured-layer.json"
        ))
        .unwrap();
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../protocol-fixtures/pdf-page-ops-ocr-structured-layer-cases.json"
        ))
        .unwrap();
        for (group, accepted) in [("refused", false), ("accepted", true)] {
            for case in cases[group].as_array().unwrap() {
                let bytes = shared_fixture_case(&base, case);
                assert_eq!(
                    parse_ocr_page_layer(&bytes, "case").is_ok(),
                    accepted,
                    "{group}: {}",
                    case["label"]
                );
            }
        }
    }

    #[test]
    fn right_to_left_words_show_each_supplementary_character_whole() {
        // An emoji after Hebrew, then Phoenician and Adlam letters, which are
        // right to left and lie beyond the Basic Multilingual Plane.
        let words: Vec<TestWord> = vec![
            ("שלום😀", [420.0, 20.0, 580.0, 60.0], "rtl"),
            (
                "\u{10900}\u{10901}\u{10902}",
                [240.0, 20.0, 400.0, 60.0],
                "rtl",
            ),
            ("\u{1E900}\u{1E901}", [60.0, 20.0, 220.0, 60.0], "rtl"),
        ];
        let saved = write_layers(
            &blank_page_pdf(600, 400),
            &[(1, bytes_of(&layer_json(&[upright(words.clone())])))],
        );
        let companion_maps = page_companion_maps(&saved, 1);
        assert_eq!(companion_maps.len(), 1);
        let operations = layer_on(&saved, 1);
        let drawn = drawn_words(&operations);
        assert_eq!(drawn.len(), words.len());
        for ((text, bbox, _), word) in words.iter().zip(&drawn) {
            assert_eq!(word.decoded_text(&companion_maps), format!("{text} "));
            assert_eq!(word.actual_text.as_deref(), Some(*text));
            assert!(word.trailing_space_outside_span);
            // One show per scalar (one 2-byte CID each), mirrored from the right edge,
            // with Tz compensated for each Tf size step so every show width equals frame.length / scalar_count.
            let scalar_count = text.chars().count();
            assert_eq!(word.matrices.len(), scalar_count + 1);
            assert_eq!(word.codes.len(), scalar_count + 1);
            let expected_advance = (bbox[2] - bbox[0]) / scalar_count as f64;
            assert!((word.matrices[0][4] - bbox[2]).abs() < 1e-3, "{text}");
            for (index, (matrix, &(show_size, show_scale))) in
                word.matrices.iter().zip(&word.show_states).enumerate()
            {
                assert!(
                    (matrix[4] - (bbox[2] - expected_advance * index as f64)).abs() < 1e-3,
                    "{text}: scalar {index}"
                );
                let show_advance = OCR_FONT_ADVANCE / 1000.0 * show_size * show_scale / 100.0;
                assert!(
                    (show_advance - expected_advance).abs() < 1e-3,
                    "{text}: scalar {index} compensated width {show_advance} != {expected_advance}"
                );
            }
        }
        let report: OcrTextVisibilityReport = serde_json::from_slice(
            &ocr_text_visibility_from_source(saved.as_slice(), saved.len() as u64, &[1], true)
                .unwrap(),
        )
        .unwrap();
        let page = &report.pages[0];
        assert!(page.evb_ocr_layer);
        assert!(!page.painted_text);
        assert!(!page.hidden_text);
        assert_eq!(page.uncertain, None);
        let lines = page.evb_ocr_lines.as_ref().unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].text,
            "שלום😀 \u{10900}\u{10901}\u{10902} \u{1E900}\u{1E901}"
        );
    }

    #[test]
    fn draws_extreme_boxes_with_a_positive_size_and_scale_inside_the_word_box() {
        // A box a hundred-millionth of a point wide on a page of one point per pixel.
        let saved = write_layers(
            &blank_page_pdf(600, 400),
            &[(
                1,
                bytes_of(&layer_json(&[upright(vec![(
                    "thin",
                    [10.0, 10.0, 10.000_000_01, 35.0],
                    "ltr",
                )])])),
            )],
        );
        let operations = layer_on(&saved, 1);
        for operation in &operations {
            match operation.operator.as_str() {
                "Tf" => assert!(number(operation, 1) > 0.0, "{operation:?}"),
                "Tz" => assert!(number(operation, 0) > 0.0, "{operation:?}"),
                _ => {}
            }
        }
        assert_eq!(visibility_lines(&saved, &[1])[0][0].1, "thin");

        // A 10 x 100 box no rectangle turned 30 degrees fills: the word keeps
        // inside it, centred, instead of spilling over its neighbours.
        let bbox = [10.0, 10.0, 20.0, 110.0];
        let saved = write_layers(
            &blank_page_pdf(600, 400),
            &[(
                1,
                bytes_of(&layer_json(&[(
                    serde_json::Value::Null,
                    30.into(),
                    vec![("tilted", bbox, "ltr")],
                )])),
            )],
        );
        let word = drawn_words(&layer_on(&saved, 1)).remove(0);
        let drawn = bounds(&word.glyph_box());
        let [left, bottom, right, top] = text_space_box(bbox, 400.0);
        assert!(
            drawn[0] >= left - 1e-6
                && drawn[1] >= bottom - 1e-6
                && drawn[2] <= right + 1e-6
                && drawn[3] <= top + 1e-6,
            "{drawn:?} spills over {:?}",
            [left, bottom, right, top]
        );
        assert!(
            ((drawn[0] + drawn[2]) / 2.0 - (left + right) / 2.0).abs() < 1e-3
                && ((drawn[1] + drawn[3]) / 2.0 - (bottom + top) / 2.0).abs() < 1e-3,
            "{drawn:?} is centred in its box"
        );
        let [a, b, _, _, _, _] = word.matrices[0];
        assert!((a - 30f64.to_radians().cos()).abs() < 1e-6 && (b - 0.5).abs() < 1e-6);
    }

    #[test]
    fn refuses_a_layer_that_would_draw_past_its_content_bounds() {
        // One right-to-left word of 400,000 letters: under a megabyte of
        // JSON, but three drawing operations per letter.
        let text = "א".repeat(400_000);
        let layer = serde_json::json!({
            "rasterWidthPx": 600, "rasterHeightPx": 400,
            "blocks": [{"lines": [{"bbox": [10, 10, 590, 40], "direction": "rtl", "words": [
                {"text": text, "bbox": [10, 10, 590, 40], "direction": "rtl", "spaceAfter": false},
            ]}]}],
        });
        let base = blank_page_pdf(600, 400);
        let mut written = false;
        let error = ocr_text_layer_to_source(
            base.as_slice(),
            base.len() as u64,
            br#"{"pages":[{"pageNumber":1,"source":0}]}"#,
            |_| Ok(bytes_of(&layer)),
            |revision| {
                written = true;
                Ok(revision.to_vec())
            },
        )
        .unwrap_err();
        assert!(!written);
        assert_eq!(
            error.downcast_ref::<NativeError>().map(|error| error.code),
            Some(NativeErrorCode::TooLarge),
            "{error}"
        );
        assert!(error.to_string().contains("draws more than"), "{error}");
    }

    #[test]
    fn one_font_serves_pages_written_in_any_order() {
        let first = write_layers(&blank_target_pdf(3), &[(3, word_layer("Three"))]);
        let second = write_layers(&first, &[(1, word_layer("One"))]);
        let document = Document::load_mem(&second).unwrap();
        assert_eq!(count_font_objects(&document), (1, 1, 1));
        assert_eq!(
            page_font_entries(&document, 1),
            page_font_entries(&document, 3)
        );
        let lines = visibility_lines(&second, &[1, 3]);
        assert_eq!(
            (lines[0][0].1.as_str(), lines[1][0].1.as_str()),
            ("One", "Three")
        );
    }

    fn blank_target_pdf_with_version(
        page_count: usize,
        header_version: &str,
        catalog_version: Option<&str>,
    ) -> Vec<u8> {
        let mut doc = Document::with_version(header_version);
        let pages_id = doc.new_object_id();
        let page_ids: Vec<ObjectId> = (0..page_count)
            .map(|_| {
                doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => dictionary! {},
                })
            })
            .collect();
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.into_iter().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => page_count as i64,
            },
        );
        let mut catalog = dictionary! { "Type" => "Catalog", "Pages" => pages_id };
        if let Some(version) = catalog_version {
            catalog.set("Version", Object::Name(version.as_bytes().to_vec()));
        }
        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", catalog_id);
        // Classic xref tables keep pre-1.5 headers intact under lopdf 0.47, which
        // otherwise promotes CrossReferenceStream outputs to %PDF-1.5 on save.
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn companion_font_graph_is_compact_canonical_and_checks_u16_overflow() {
        // Build a page with 105 distinct scalars including astral characters so
        // `/ToUnicode` splits cleanly across two `bfchar` blocks (100 + 5).
        let mut big_word = String::from("🙂");
        for code in 0x0100u32..(0x0100 + 104) {
            big_word.push(char::from_u32(code).unwrap());
        }
        let saved = write_layers(&blank_target_pdf(1), &[(1, word_layer(&big_word))]);
        let doc = Document::load_mem(&saved).unwrap();
        // Pure astral page must not allocate the legacy BMP Tesseract font.
        assert_eq!(count_font_objects(&doc), (1, 1, 1));
        let fonts = page_font_entries(&doc, 1);
        assert_eq!(fonts.len(), 1);
        assert_eq!(fonts[0].0, b"EVBOcr_astral");
        let type0 = doc.get_dictionary(fonts[0].1).unwrap();
        assert_eq!(
            type0.get(b"Encoding").unwrap().as_name().unwrap(),
            b"Identity-H"
        );
        assert!(type0.has(OCR_COMPANION_FONT_KEY));
        let descendant = type0.get(b"DescendantFonts").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap();
        let cid_dict = doc.get_dictionary(descendant).unwrap();
        assert_eq!(cid_dict.get(b"DW").unwrap().as_i64().unwrap(), 500);
        let cid_to_gid_id = cid_dict
            .get(b"CIDToGIDMap")
            .unwrap()
            .as_reference()
            .unwrap();
        let cid_to_gid = doc
            .get_object(cid_to_gid_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .as_slice();
        // Compact entries 0..=105: entry 0 -> GID 0, entries 1..=105 -> blank GID 1.
        assert_eq!(cid_to_gid.len(), (105 + 1) * 2);
        assert_eq!(&cid_to_gid[..2], &[0, 0]);
        assert!(cid_to_gid[2..].chunks_exact(2).all(|gid| gid == [0, 1]));

        let to_unicode_id = type0.get(b"ToUnicode").unwrap().as_reference().unwrap();
        let cmap_bytes = &doc
            .get_object(to_unicode_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content;
        let cmap = std::str::from_utf8(cmap_bytes).unwrap();
        assert!(!cmap.contains("FEFF"), "ToUnicode must omit BOM");
        assert!(cmap.contains("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange"));
        assert!(cmap.contains("100 beginbfchar\n"));
        assert!(cmap.contains("5 beginbfchar\n"));
        assert!(cmap.contains("<0001> <0100>\n"));
        assert!(cmap.contains("<0069> <D83DDE42>\n"));
        let parsed = parse_companion_to_unicode(cmap_bytes).unwrap();
        assert_eq!(parsed.len(), 105);
        assert_eq!(parsed[&1], '\u{0100}');
        assert_eq!(parsed[&105], '🙂');

        // Validate u16 overflow guard on > 65,535 distinct scalars.
        let mut overflow_text = String::with_capacity(65_536 * 4);
        overflow_text.push('🙂');
        let mut code = 0x0021u32;
        let mut count = 1usize;
        while count < 65_536 {
            if let Some(ch) = char::from_u32(code) {
                if !ch.is_control() && !ch.is_whitespace() && ch != '🙂' {
                    overflow_text.push(ch);
                    count += 1;
                }
            }
            code += 1;
        }
        let overflow_layer = OcrStructuredPageLayer {
            raster_width_px: 612.0,
            raster_height_px: 792.0,
            rendered_width_px: None,
            rendered_height_px: None,
            preprocess_inverse: None,
            blocks: vec![OcrStructuredBlock {
                role: None,
                heading_level: None,
                table_cell: None,
                lines: vec![OcrStructuredLine {
                    bbox: [20.0, 80.0, 200.0, 100.0],
                    direction: OcrTextDirection::Ltr,
                    baseline: None,
                    text_angle: None,
                    paragraph_break: None,
                    words: vec![OcrStructuredWord {
                        text: overflow_text,
                        bbox: [20.0, 80.0, 200.0, 100.0],
                        direction: OcrTextDirection::Ltr,
                        space_after: false,
                    }],
                }],
            }],
            has_bmp_words: false,
            has_astral_words: true,
        };
        let err = CompanionCodebook::from_layer(&overflow_layer)
            .err()
            .expect("65536 distinct scalars must fail with TooLarge");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|error| error.code),
            Some(NativeErrorCode::TooLarge)
        );
    }

    #[test]
    fn companion_codebook_reuses_equal_sets_isolates_distinct_and_cleans_stale_aliases() {
        let base = blank_target_pdf(3);
        let run1 = write_layers(&base, &[(1, word_layer("A🙂Z"))]);
        assert!(run1.starts_with(&base));
        let run1_doc = Document::load_mem(&run1).unwrap();
        let page1_font_id = page_font_entries(&run1_doc, 1)[0].1;

        // Second independent run (fresh OcrFontCache):
        // - Page 2 uses the exact same scalar set in changed order ("Z🙂A") -> must reuse page 1's font ID.
        // - Page 3 uses a distinct scalar set ("A𐤀🙂Z") with overlapping CIDs -> must allocate a new font ID.
        let run2 = write_layers(
            &run1,
            &[(2, word_layer("Z🙂A")), (3, word_layer("A\u{10900}🙂Z"))],
        );
        assert!(run2.starts_with(&run1));
        let run2_doc = Document::load_mem(&run2).unwrap();
        assert_eq!(count_font_objects(&run2_doc), (2, 2, 2));
        let page2_font_id = page_font_entries(&run2_doc, 2)[0].1;
        let page3_font_id = page_font_entries(&run2_doc, 3)[0].1;
        assert_eq!(page1_font_id, page2_font_id);
        assert_ne!(page1_font_id, page3_font_id);
        let lines = visibility_lines(&run2, &[1, 2, 3]);
        assert_eq!(lines[0][0].1, "A🙂Z");
        assert_eq!(lines[1][0].1, "Z🙂A");
        assert_eq!(lines[2][0].1, "A\u{10900}🙂Z");

        // Third run replaces page 1 with BMP-only text -> stale EVBOcr_astral alias removed on page 1,
        // while pages 2 and 3 keep their companion fonts and exact text intact.
        let run3 = write_layers(&run2, &[(1, word_layer("Plain"))]);
        assert!(run3.starts_with(&run2));
        let run3_doc = Document::load_mem(&run3).unwrap();
        let page1_fonts = page_font_entries(&run3_doc, 1);
        assert_eq!(page1_fonts.len(), 1);
        assert_eq!(page1_fonts[0].0, b"EVBOcr_f_0_0");
        assert_eq!(page_font_entries(&run3_doc, 2)[0].1, page1_font_id);
        assert_eq!(page_font_entries(&run3_doc, 3)[0].1, page3_font_id);
        let lines_after = visibility_lines(&run3, &[1, 2, 3]);
        assert_eq!(lines_after[0][0].1, "Plain");
        assert_eq!(lines_after[1][0].1, "Z🙂A");
        assert_eq!(lines_after[2][0].1, "A\u{10900}🙂Z");
    }

    #[test]
    fn companion_reuse_rejects_tampered_digest_hint_and_preserves_bmp_candidate_budget() {
        // 1. Tamper a companion font's ToUnicode while keeping its digest hint:
        //    next write with the same codebook must NOT reuse the tampered object.
        let first = write_layers(&blank_target_pdf(2), &[(1, word_layer("A🙂Z"))]);
        let mut tampered_doc = Document::load_mem(&first).unwrap();
        let tampered_font_id = page_font_entries(&tampered_doc, 1)[0].1;
        let to_unicode_id = tampered_doc
            .get_dictionary(tampered_font_id)
            .unwrap()
            .get(b"ToUnicode")
            .unwrap()
            .as_reference()
            .unwrap();
        tampered_doc
            .get_object_mut(to_unicode_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .set_plain_content(b"% tampered".to_vec());
        let mut tampered_bytes = Vec::new();
        tampered_doc.save_to(&mut tampered_bytes).unwrap();

        let second = write_layers(&tampered_bytes, &[(2, word_layer("A🙂Z"))]);
        let after = Document::load_mem(&second).unwrap();
        let page2_font_id = page_font_entries(&after, 2)[0].1;
        assert_ne!(
            page2_font_id, tampered_font_id,
            "structural font_graph_fingerprint must reject a tampered digest hint"
        );
        assert_eq!(visibility_lines(&second, &[2])[0][0].1, "A🙂Z");

        // 2. Place > MAX_SHARED_FONT_CANDIDATES distinct companion fonts ahead of
        //    one BMP Tesseract font on a reachable page, then write a BMP page:
        //    companion fonts must not consume the BMP candidate budget or prevent BMP reuse.
        let mut budget_doc = Document::load_mem(&blank_target_pdf(3)).unwrap();
        let mut seed_fonts = Dictionary::new();
        for index in 0..(MAX_SHARED_FONT_CANDIDATES + 4) {
            let scalar = char::from_u32(0x1F600 + index as u32).unwrap();
            let layer = parse_ocr_page_layer(&word_layer(&scalar.to_string()), "cb").unwrap();
            let codebook = CompanionCodebook::from_layer(&layer).unwrap().unwrap();
            let id = add_companion_font(&mut budget_doc, &codebook);
            seed_fonts.set(format!("EVBOcr_astral_{index}"), id);
        }
        let existing_bmp_id = add_tesseract_font(&mut budget_doc);
        seed_fonts.set("EVBOcr_f_0_0", existing_bmp_id);
        let page3_id = budget_doc.get_pages()[&3];
        budget_doc
            .get_dictionary_mut(page3_id)
            .unwrap()
            .set("Resources", dictionary! { "Font" => seed_fonts });
        let mut budget_bytes = Vec::new();
        budget_doc.save_to(&mut budget_bytes).unwrap();

        let written = write_layers(
            &budget_bytes,
            &[(1, word_layer("🙂")), (2, word_layer("ReusedBmp"))],
        );
        let written_doc = Document::load_mem(&written).unwrap();
        assert_eq!(
            page_font_entries(&written_doc, 2)[0].1,
            existing_bmp_id,
            "BMP candidate seeding must ignore companion fonts and still find the existing BMP font"
        );
    }

    #[test]
    fn mirrored_companion_actual_text_promotes_catalog_version_below_1_5_and_preserves_higher() {
        let rtl_astral = bytes_of(&layer_json(&[upright(vec![(
            "A\u{10900}🙂Z",
            [100.0, 20.0, 260.0, 60.0],
            "rtl",
        )])]));
        let ltr_astral = word_layer("A🙂Z");

        let catalog_version = |bytes: &[u8]| -> Option<Vec<u8>> {
            let doc = Document::load_mem(bytes).unwrap();
            let root = doc.root_id().unwrap();
            doc.get_dictionary(root)
                .unwrap()
                .get(b"Version")
                .ok()
                .and_then(|value| value.as_name().ok())
                .map(<[u8]>::to_vec)
        };

        // %PDF-1.4 with mirrored companion word -> catalog /Version promoted to /1.5.
        let base_14 = blank_target_pdf_with_version(1, "1.4", None);
        let promoted = write_layers(&base_14, &[(1, rtl_astral.clone())]);
        assert_eq!(catalog_version(&promoted), Some(b"1.5".to_vec()));

        // %PDF-1.4 with LTR-only companion word (no ActualText span) -> catalog untouched.
        let unpromoted = write_layers(&base_14, &[(1, ltr_astral)]);
        assert_eq!(catalog_version(&unpromoted), None);

        // %PDF-1.3 with catalog /Version /1.4 + mirrored companion -> promoted to /1.5.
        let base_13_cat14 = blank_target_pdf_with_version(1, "1.3", Some("1.4"));
        let promoted_from_14 = write_layers(&base_13_cat14, &[(1, rtl_astral.clone())]);
        assert_eq!(catalog_version(&promoted_from_14), Some(b"1.5".to_vec()));

        // %PDF-1.4 with catalog /Version /1.6 + mirrored companion -> preserves /1.6.
        let base_14_cat16 = blank_target_pdf_with_version(1, "1.4", Some("1.6"));
        let preserved_16 = write_layers(&base_14_cat16, &[(1, rtl_astral.clone())]);
        assert_eq!(catalog_version(&preserved_16), Some(b"1.6".to_vec()));

        // %PDF-1.7 (no catalog /Version) + mirrored companion -> preserves 1.7 without setting /1.5.
        let base_17 = blank_target_pdf_with_version(1, "1.7", None);
        let preserved_17 = write_layers(&base_17, &[(1, rtl_astral)]);
        assert_eq!(catalog_version(&preserved_17), None);
    }

    #[test]
    fn visibility_retains_legacy_actual_text_repair_and_rejects_malformed_companion_maps() {
        let inspect = |bytes: &[u8]| -> OcrPageTextVisibility {
            let report: OcrTextVisibilityReport = serde_json::from_slice(
                &ocr_text_visibility_from_source(bytes, bytes.len() as u64, &[1], true).unwrap(),
            )
            .unwrap();
            report.pages.into_iter().next().unwrap()
        };

        // 1. Valid mirrored companion layer -> evbOcrLayer=true, paintedText=false, hiddenText=false.
        let rtl_layer = bytes_of(&layer_json(&[upright(vec![(
            "A\u{10900}🙂Z",
            [100.0, 20.0, 260.0, 60.0],
            "rtl",
        )])]));
        let valid_pdf = write_layers(&blank_page_pdf(600, 400), &[(1, rtl_layer)]);
        let valid_page = inspect(&valid_pdf);
        assert!(valid_page.evb_ocr_layer);
        assert!(!valid_page.painted_text);
        assert!(!valid_page.hidden_text);
        assert_eq!(
            valid_page.evb_ocr_lines.as_ref().unwrap()[0].text,
            "A\u{10900}🙂Z"
        );

        // 2. Legacy line-wide /ActualText (without /EVBOcrWord true) still flags hiddenText=true.
        let mut legacy_doc = Document::load_mem(&blank_target_pdf(1)).unwrap();
        let page_id = legacy_doc.get_pages()[&1];
        let tesseract = add_tesseract_font(&mut legacy_doc);
        legacy_doc.get_dictionary_mut(page_id).unwrap().set(
            "Resources",
            dictionary! { "Font" => dictionary! { "EVBOcr_f_0_0" => tesseract } },
        );
        let legacy_stream = legacy_doc.add_object(Stream::new(
            Dictionary::new(),
            b"% EVB_VIEWER_OCR_LAYER_BEGIN\nBT 3 Tr /EVBOcr_f_0_0 12 Tf /Span <</ActualText <FEFF0041>>> BDC 1 0 0 1 10 10 Tm <0041> Tj EMC ET\n% EVB_VIEWER_OCR_LAYER_END\n".to_vec(),
        ));
        legacy_doc
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Contents", legacy_stream);
        let mut legacy_bytes = Vec::new();
        legacy_doc.save_to(&mut legacy_bytes).unwrap();
        let legacy_page = inspect(&legacy_bytes);
        assert!(legacy_page.evb_ocr_layer);
        assert!(legacy_page.hidden_text);

        // 3. Malformed companion /ToUnicode -> evbOcrLines must be None (never literal CIDs).
        let mut malformed_doc = Document::load_mem(&valid_pdf).unwrap();
        let companion_id = page_font_entries(&malformed_doc, 1)[0].1;
        let to_unicode_id = malformed_doc
            .get_dictionary(companion_id)
            .unwrap()
            .get(b"ToUnicode")
            .unwrap()
            .as_reference()
            .unwrap();
        malformed_doc
            .get_object_mut(to_unicode_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .set_plain_content(b"1 beginbfchar\n<0001> <D800>\nendbfchar\n".to_vec());
        let mut malformed_bytes = Vec::new();
        malformed_doc.save_to(&mut malformed_bytes).unwrap();
        let malformed_page = inspect(&malformed_bytes);
        assert!(malformed_page.evb_ocr_layer);
        assert!(malformed_page.hidden_text);
        assert_eq!(malformed_page.evb_ocr_lines, None);

        // 4. Unknown CID in companion stream -> evbOcrLines must be None (never literal CIDs).
        let mut unknown_doc = Document::load_mem(&valid_pdf).unwrap();
        let page_id = unknown_doc.get_pages()[&1];
        let content_id = unknown_doc.get_page_contents(page_id)[0];
        let replacement_stream = b"% EVB_VIEWER_OCR_LAYER_BEGIN\nBT 3 Tr /EVBOcr_astral 12 Tf 1 0 0 1 10 10 Tm [<00FF>] TJ ET\n% EVB_VIEWER_OCR_LAYER_END\n".to_vec();
        unknown_doc
            .get_object_mut(content_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .set_plain_content(replacement_stream);
        let mut unknown_bytes = Vec::new();
        unknown_doc.save_to(&mut unknown_bytes).unwrap();
        let unknown_page = inspect(&unknown_bytes);
        assert!(unknown_page.evb_ocr_layer);
        assert_eq!(unknown_page.evb_ocr_lines, None);
    }

    #[test]
    fn batched_ocr_shares_and_isolates_companion_codebooks_across_chunk_boundary() {
        let total_pages = OCR_STREAMING_BATCH_PAGES + 3;
        let base = blank_target_pdf_classic_xref(total_pages);
        let page_layers: Vec<Vec<u8>> = (1..=total_pages)
            .map(|page| match page {
                1 => word_layer("A🙂Z"),
                p if p == OCR_STREAMING_BATCH_PAGES + 1 => word_layer("Z🙂A"),
                p if p == OCR_STREAMING_BATCH_PAGES + 2 => word_layer("A\u{10900}🙂Z"),
                _ => word_layer("Plain"),
            })
            .collect();
        let instructions = serde_json::json!({
            "pages": (1..=total_pages)
                .map(|page| serde_json::json!({ "pageNumber": page, "source": page - 1 }))
                .collect::<Vec<_>>()
        })
        .to_string();
        let mut sink = base.clone();
        ocr_text_layer_to_source_batched(
            base.as_slice(),
            base.len() as u64,
            instructions.as_bytes(),
            |index| Ok(page_layers[index].clone()),
            |_offset, revision| {
                sink.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();
        let saved = Document::load_mem(&sink).unwrap();
        // 1 BMP Tesseract font + 2 distinct companion fonts (shared between page 1 and page 65, distinct on page 66).
        assert_eq!(count_font_objects(&saved), (3, 3, 3));
        assert_eq!(
            page_font_entries(&saved, 1)[0].1,
            page_font_entries(&saved, (OCR_STREAMING_BATCH_PAGES + 1) as u32)[0].1,
            "equal companion codebooks must share one font object across the 64-page batch boundary"
        );
        assert_ne!(
            page_font_entries(&saved, 1)[0].1,
            page_font_entries(&saved, (OCR_STREAMING_BATCH_PAGES + 2) as u32)[0].1,
            "distinct companion codebooks must stay isolated across the 64-page batch boundary"
        );
        let sample = [
            1u32,
            2u32,
            (OCR_STREAMING_BATCH_PAGES + 1) as u32,
            (OCR_STREAMING_BATCH_PAGES + 2) as u32,
            total_pages as u32,
        ];
        let lines = visibility_lines(&sink, &sample);
        assert_eq!(lines[0][0].1, "A🙂Z");
        assert_eq!(lines[1][0].1, "Plain");
        assert_eq!(lines[2][0].1, "Z🙂A");
        assert_eq!(lines[3][0].1, "A\u{10900}🙂Z");
        assert_eq!(lines[4][0].1, "Plain");
    }

    #[test]
    fn ocr_cover_proof_and_form_inspection_share_one_page_budget_without_per_draw_reset() {
        let build_pdf = |masked_draws: usize, append_opaque_form: bool| -> Vec<u8> {
            let mut document = Document::with_version("1.5");
            let mask_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 1,
                    "Height" => 1,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                vec![255],
            ));
            let masked_image_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 1,
                    "Height" => 1,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                    "SMask" => mask_id,
                },
                vec![0],
            ));
            let opaque_image_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 1,
                    "Height" => 1,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                vec![0],
            ));
            let masked_form_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "ImMask" => masked_image_id },
                    },
                },
                b"q 600 0 0 800 0 0 cm /ImMask Do Q".to_vec(),
            ));
            let opaque_form_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "ImOpaque" => opaque_image_id },
                    },
                },
                b"q 600 0 0 800 0 0 cm /ImOpaque Do Q".to_vec(),
            ));
            let font_id = document.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let mut content = String::from("BT /F1 12 Tf 10 10 Td (hello) Tj ET\n");
            for _ in 0..masked_draws {
                content.push_str("/FmMask Do\n");
            }
            if append_opaque_form {
                content.push_str("/FmOpaque Do\n");
            }
            let content_id = document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
            let pages_id = document.new_object_id();
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! {
                        "FmMask" => masked_form_id,
                        "FmOpaque" => opaque_form_id,
                    },
                    "Font" => dictionary! { "F1" => font_id },
                },
                "Contents" => content_id,
            });
            document.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![page_id.into()],
                    "Count" => 1,
                }),
            );
            let catalog_id = document.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            document.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            document.save_to(&mut bytes).unwrap();
            bytes
        };

        // 1. 300 draws: each phase alone is under 512, but cover proof + Form
        // text inspection share one 512-visit budget (600 > 512) and fail closed.
        let shared_pdf = build_pdf(300, false);
        let shared_report: serde_json::Value = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                shared_pdf.as_slice(),
                shared_pdf.len() as u64,
                &[1],
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            shared_report["pages"][0]["uncertain"].as_str(),
            Some("the page's Form XObjects exceed the inspection budget")
        );

        // 2. 600 failed cover draws followed by an opaque cover Form: cover proof
        // exhausts the single page budget before reaching /FmOpaque, so both
        // visibility and strip_previous_ocr_text fail closed.
        let exhausted_pdf = build_pdf(600, true);
        let exhausted_report: serde_json::Value = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                exhausted_pdf.as_slice(),
                exhausted_pdf.len() as u64,
                &[1],
                false,
            )
            .unwrap(),
        )
        .unwrap();
        let page = &exhausted_report["pages"][0];
        assert_eq!(page["paintedText"].as_bool(), Some(true));
        assert_eq!(page["hiddenText"].as_bool(), Some(false));
        assert_eq!(
            page["uncertain"].as_str(),
            Some("the page's Form XObjects exceed the inspection budget")
        );
        let ops = operators_after_strip(&exhausted_pdf);
        assert!(
            ops.iter().any(|op| op == "Tj"),
            "strip_previous_ocr_text must fail closed and keep text once cover budget is exhausted"
        );

        // 3. Repeated draws also share one byte-decode budget without resetting per draw.
        let small_pdf = build_pdf(3, true);
        let (source, incremental) = incremental_from_bytes(&small_pdf).unwrap();
        let page_id = PageTreeResolver::new(&incremental.previous_document)
            .unwrap()
            .page_id(&incremental.previous_document, 1)
            .unwrap();
        let structural = Some(&source as StructuralSource);
        let identity = crate::split_pages::PdfMatrix::IDENTITY;
        // /FmMask content is 33 bytes; 64-byte budget admits 1 draw (31 bytes left)
        // and exhausts on the second draw rather than resetting per draw.
        let cover = PageCover::read(&incremental.previous_document, page_id)
            .unwrap()
            .with_budget(64, MAX_OCR_PAGE_FORM_VISITS);
        assert!(!cover.covers(&incremental, structural, b"FmMask", identity));
        assert!(!cover.budget.is_exhausted());
        assert!(!cover.covers(&incremental, structural, b"FmMask", identity));
        assert!(cover.budget.is_exhausted());
        assert!(
            !cover.covers(&incremental, structural, b"FmOpaque", identity),
            "subsequent Form cover proof must fail closed once byte budget is exhausted"
        );

        // 4. Filtered Form streams with large encoded bodies (small decoded output)
        //    and corrupt streams that fail decompression must both charge their raw
        //    encoded bytes to the single shared page budget.
        let mut filtered_doc = Document::with_version("1.7");
        let f_pages = filtered_doc.new_object_id();
        // ASCIIHexDecode stream: 80-byte raw encoded body ("20" * 40, plus whitespace)
        // that decodes to a tiny 4-byte body ("q Q\n" = "7120510A").
        let mut hex_encoded = vec![b' '; 72];
        hex_encoded.extend_from_slice(b"7120510A>");
        let large_encoded_id = filtered_doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Filter" => "ASCIIHexDecode",
            },
            hex_encoded,
        ));
        // Corrupt FlateDecode stream: 80-byte raw encoded body that always fails decode.
        let corrupt_flate_id = filtered_doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Filter" => "FlateDecode",
            },
            vec![0xFF; 80],
        ));
        let f_content_id = filtered_doc.add_object(Stream::new(
            Dictionary::new(),
            b"/FmHex Do /FmCorrupt Do".to_vec(),
        ));
        let f_page_id = filtered_doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => f_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! {
                    "FmHex" => large_encoded_id,
                    "FmCorrupt" => corrupt_flate_id,
                },
            },
            "Contents" => f_content_id,
        });
        filtered_doc.set_object(
            f_pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![f_page_id.into()], "Count" => 1 },
        );
        let f_catalog =
            filtered_doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => f_pages });
        filtered_doc.trailer.set("Root", f_catalog);
        let mut filtered_bytes = Vec::new();
        filtered_doc.save_to(&mut filtered_bytes).unwrap();

        let (f_source, f_inc) = incremental_from_bytes(&filtered_bytes).unwrap();
        let f_resolved_page = PageTreeResolver::new(&f_inc.previous_document)
            .unwrap()
            .page_id(&f_inc.previous_document, 1)
            .unwrap();
        let f_structural = Some(&f_source as StructuralSource);

        // (a) Large raw encoded body (81 bytes) + tiny decoded body (4 bytes) = 85 bytes/draw.
        //     With a 200-byte budget, 2 draws consume 170 bytes and the 3rd draw exhausts it.
        let hex_cover = PageCover::read(&f_inc.previous_document, f_resolved_page)
            .unwrap()
            .with_budget(200, MAX_OCR_PAGE_FORM_VISITS);
        assert!(!hex_cover.covers(&f_inc, f_structural, b"FmHex", identity));
        assert!(!hex_cover.budget.is_exhausted());
        assert_eq!(hex_cover.budget.remaining_bytes(), 115);
        assert!(!hex_cover.covers(&f_inc, f_structural, b"FmHex", identity));
        assert!(!hex_cover.budget.is_exhausted());
        assert_eq!(hex_cover.budget.remaining_bytes(), 30);
        assert!(!hex_cover.covers(&f_inc, f_structural, b"FmHex", identity));
        assert!(
            hex_cover.budget.is_exhausted(),
            "repeated draws of a Form with large encoded body must exhaust the shared byte budget"
        );

        // (b) Corrupt FlateDecode stream (80 raw bytes): failed decodes still charge raw bytes.
        //     With a 200-byte budget, 2 failed draws consume 160 bytes and the 3rd exhausts it.
        let corrupt_cover = PageCover::read(&f_inc.previous_document, f_resolved_page)
            .unwrap()
            .with_budget(200, MAX_OCR_PAGE_FORM_VISITS);
        assert!(!corrupt_cover.covers(&f_inc, f_structural, b"FmCorrupt", identity));
        assert!(!corrupt_cover.budget.is_exhausted());
        assert_eq!(corrupt_cover.budget.remaining_bytes(), 120);
        assert!(!corrupt_cover.covers(&f_inc, f_structural, b"FmCorrupt", identity));
        assert!(!corrupt_cover.budget.is_exhausted());
        assert_eq!(corrupt_cover.budget.remaining_bytes(), 40);
        assert!(!corrupt_cover.covers(&f_inc, f_structural, b"FmCorrupt", identity));
        assert!(
            corrupt_cover.budget.is_exhausted(),
            "repeated failed Form decodes must exhaust the shared byte budget"
        );
    }

    #[test]
    fn ocr_cover_proof_keeps_optional_content_scope_local_to_marked_sequence() {
        let build_pdf = |page_body: &[u8], form_body: Option<&[u8]>| -> Vec<u8> {
            let mut doc = Document::with_version("1.5");
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let ocg_id = doc.add_object(dictionary! {
                "Type" => "OCG",
                "Name" => Object::string_literal("Layer"),
            });
            let gs_id = doc.add_object(dictionary! {
                "Type" => "ExtGState",
                "ca" => 0.5,
            });
            let image_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 100,
                    "Height" => 100,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                vec![0u8; 100],
            ));
            let mut xobjects = dictionary! { "Im" => image_id };
            if let Some(body) = form_body {
                let form_id = doc.add_object(Stream::new(
                    dictionary! {
                        "Type" => "XObject",
                        "Subtype" => "Form",
                        "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                        "Resources" => dictionary! {
                            "XObject" => dictionary! { "Im" => image_id },
                            "Properties" => dictionary! { "Layer" => ocg_id },
                        },
                    },
                    body.to_vec(),
                ));
                xobjects.set("Fm", form_id);
            }
            let content_id = doc.add_object(Stream::new(Dictionary::new(), page_body.to_vec()));
            let pages_id = doc.new_object_id();
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "F1" => font_id },
                    "XObject" => xobjects,
                    "Properties" => dictionary! { "Layer" => ocg_id },
                    "ExtGState" => dictionary! { "GS1" => gs_id },
                },
                "Contents" => content_id,
            });
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            bytes
        };

        let text = "BT /F1 12 Tf 10 10 Td (old) Tj ET";
        let draw = "q 100 0 0 100 0 0 cm /Im Do Q";

        // Page-level optional-content scope and ExtGState.
        let page_cases: Vec<(&str, String, bool)> = vec![
            (
                "page closed OC before draw",
                format!("{text} /OC /Layer BDC 1 w EMC {draw}"),
                true,
            ),
            (
                "page Span BDC around draw",
                format!("{text} /Span << /Lang (en) >> BDC {draw} EMC"),
                true,
            ),
            (
                "page OC BDC around draw",
                format!("{text} /OC /Layer BDC {draw} EMC"),
                false,
            ),
            (
                "page OC BDC with nested BMC/EMC before draw",
                format!("{text} /OC /Layer BDC /Span BMC EMC {draw} EMC"),
                false,
            ),
            (
                "page ExtGState before draw",
                format!("{text} /GS1 gs {draw}"),
                false,
            ),
        ];
        for (label, body, expect_cover) in page_cases {
            let pdf = build_pdf(body.as_bytes(), None);
            assert_eq!(
                painted_and_hidden(&pdf),
                (!expect_cover, expect_cover),
                "{label}"
            );
            let ops = operators_after_strip(&pdf);
            assert_eq!(
                ops.iter().any(|op| op == "Tj"),
                !expect_cover,
                "{label}: Tj stripping mismatch"
            );
        }

        // Form-level optional-content scope.
        let page_draw_form = format!("{text} /Fm Do");
        let form_cases: Vec<(&str, String, bool)> = vec![
            (
                "form closed OC before draw",
                format!("/OC /Layer BDC 1 w EMC {draw}"),
                true,
            ),
            (
                "form Span BDC around draw",
                format!("/Span << /Lang (en) >> BDC {draw} EMC"),
                true,
            ),
            (
                "form OC BDC around draw",
                format!("/OC /Layer BDC {draw} EMC"),
                false,
            ),
            (
                "form OC BDC with nested BMC/EMC before draw",
                format!("/OC /Layer BDC /Span BMC EMC {draw} EMC"),
                false,
            ),
        ];
        for (label, form_body, expect_cover) in form_cases {
            let pdf = build_pdf(page_draw_form.as_bytes(), Some(form_body.as_bytes()));
            assert_eq!(
                painted_and_hidden(&pdf),
                (!expect_cover, expect_cover),
                "{label}"
            );
            let ops = operators_after_strip(&pdf);
            assert_eq!(
                ops.iter().any(|op| op == "Tj"),
                !expect_cover,
                "{label}: Tj stripping mismatch"
            );
        }
    }

    #[test]
    fn ocr_cover_proof_accepts_filtered_form_within_depth_ceiling_and_refuses_over() {
        let hex_encode = |bytes: &[u8]| -> Vec<u8> {
            let mut out = String::with_capacity(bytes.len() * 2 + 1);
            for byte in bytes {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "{byte:02X}");
            }
            out.push('>');
            out.into_bytes()
        };

        let build_chain_pdf = |depth: usize| -> Vec<u8> {
            let mut doc = Document::with_version("1.5");
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let image_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 100,
                    "Height" => 100,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                vec![0u8; 100],
            ));
            let mut child_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), 0.into()],
                    "Filter" => "ASCIIHexDecode",
                    "Resources" => dictionary! { "XObject" => dictionary! { "Im" => image_id } },
                },
                hex_encode(b"q 100 0 0 100 0 0 cm /Im Do Q"),
            ));
            for level in (0..depth - 1).rev() {
                let child_name = format!("F{}", level + 1);
                let body = format!("/{child_name} Do").into_bytes();
                child_id = doc.add_object(Stream::new(
                    dictionary! {
                        "Type" => "XObject",
                        "Subtype" => "Form",
                        "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                        "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), 0.into()],
                        "Resources" => dictionary! {
                            "XObject" => dictionary! { child_name.as_str() => child_id },
                        },
                    },
                    body,
                ));
            }
            let content_id = doc.add_object(Stream::new(
                Dictionary::new(),
                b"BT /F1 12 Tf 10 10 Td (old) Tj ET /F0 Do".to_vec(),
            ));
            let pages_id = doc.new_object_id();
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "F1" => font_id },
                    "XObject" => dictionary! { "F0" => child_id },
                },
                "Contents" => content_id,
            });
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            bytes
        };

        let inspect = |pdf: &[u8]| -> OcrPageTextVisibility {
            let report: OcrTextVisibilityReport = serde_json::from_slice(
                &ocr_text_visibility_from_source(pdf, pdf.len() as u64, &[1], false).unwrap(),
            )
            .unwrap();
            report.pages.into_iter().next().unwrap()
        };

        // 16 distinct Forms ending in /ASCIIHexDecode opaque image: cover holds, text stripped.
        let pdf_16 = build_chain_pdf(16);
        let vis_16 = inspect(&pdf_16);
        assert!(!vis_16.painted_text && vis_16.hidden_text);
        assert_eq!(vis_16.uncertain, None);
        assert!(!operators_after_strip(&pdf_16).iter().any(|op| op == "Tj"));

        // 17 distinct Forms: depth ceiling exceeded -> cover fails, text retained, inspection uncertain.
        let pdf_17 = build_chain_pdf(17);
        let vis_17 = inspect(&pdf_17);
        assert!(vis_17.painted_text && !vis_17.hidden_text);
        assert!(vis_17.uncertain.is_some());
        assert!(operators_after_strip(&pdf_17).iter().any(|op| op == "Tj"));

        // SMaskInData 0 vs 1 on direct opaque image.
        let smask_zero = scanned_page_pdf(UNDER_SCAN, dictionary! { "SMaskInData" => 0 });
        assert_eq!(painted_and_hidden(&smask_zero), (false, true));
        assert!(!operators_after_strip(&smask_zero)
            .iter()
            .any(|op| op == "Tj"));
        let smask_one = scanned_page_pdf(UNDER_SCAN, dictionary! { "SMaskInData" => 1 });
        assert_eq!(painted_and_hidden(&smask_one), (true, false));
        assert!(operators_after_strip(&smask_one)
            .iter()
            .any(|op| op == "Tj"));

        // Form dictionary edge cases: /Filter null & [], /Resources null, /Group, /OC, and two Do ops.
        let build_form_variant =
            |extra_form_keys: Dictionary, null_resources: bool, form_body: &[u8]| -> Vec<u8> {
                let mut doc = Document::with_version("1.5");
                let font_id = doc.add_object(dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Helvetica",
                });
                let image_id = doc.add_object(Stream::new(
                    dictionary! {
                        "Type" => "XObject",
                        "Subtype" => "Image",
                        "Width" => 100,
                        "Height" => 100,
                        "ColorSpace" => "DeviceGray",
                        "BitsPerComponent" => 8,
                    },
                    vec![0u8; 100],
                ));
                let mut form_dict = dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                };
                if null_resources {
                    form_dict.set("Resources", Object::Null);
                } else {
                    form_dict.set(
                        "Resources",
                        dictionary! { "XObject" => dictionary! { "Im" => image_id } },
                    );
                }
                form_dict.extend(&extra_form_keys);
                let form_id = doc.add_object(Stream::new(form_dict, form_body.to_vec()));
                let content_id = doc.add_object(Stream::new(
                    Dictionary::new(),
                    b"BT /F1 12 Tf 10 10 Td (old) Tj ET /Fm Do".to_vec(),
                ));
                let pages_id = doc.new_object_id();
                let page_id = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! {
                        "Font" => dictionary! { "F1" => font_id },
                        "XObject" => dictionary! { "Fm" => form_id, "Im" => image_id },
                    },
                    "Contents" => content_id,
                });
                doc.set_object(
                    pages_id,
                    dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
                );
                let catalog_id =
                    doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
                doc.trailer.set("Root", catalog_id);
                let mut bytes = Vec::new();
                doc.save_to(&mut bytes).unwrap();
                bytes
            };

        let draw = b"q 100 0 0 100 0 0 cm /Im Do Q";
        for (label, extra, null_res, body, expect_cover) in [
            (
                "Filter null",
                dictionary! { "Filter" => Object::Null },
                false,
                draw.as_slice(),
                true,
            ),
            (
                "Filter empty array",
                dictionary! { "Filter" => Vec::<Object>::new() },
                false,
                draw.as_slice(),
                true,
            ),
            (
                "Resources null inherits page XObjects",
                Dictionary::new(),
                true,
                draw.as_slice(),
                true,
            ),
            (
                "Form Group refuses cover",
                dictionary! { "Group" => dictionary! { "S" => "Transparency" } },
                false,
                draw.as_slice(),
                false,
            ),
            (
                "Form OC refuses cover",
                dictionary! { "OC" => dictionary! { "Type" => "OCG", "Name" => "L" } },
                false,
                draw.as_slice(),
                false,
            ),
            (
                "Form with two Do ops refuses cover",
                Dictionary::new(),
                false,
                b"q 100 0 0 100 0 0 cm /Im Do Q q 100 0 0 100 0 0 cm /Im Do Q".as_slice(),
                false,
            ),
        ] {
            let pdf = build_form_variant(extra, null_res, body);
            assert_eq!(
                painted_and_hidden(&pdf),
                (!expect_cover, expect_cover),
                "{label}"
            );
            assert_eq!(
                operators_after_strip(&pdf).iter().any(|op| op == "Tj"),
                !expect_cover,
                "{label}: Tj stripping mismatch"
            );
        }
    }

    #[test]
    fn text_rendering_mode_refuses_fractional_and_out_of_range_tr() {
        for (label, stream) in [
            (
                "fractional 3.5 Tr",
                b"BT /F1 12 Tf 3.5 Tr 10 10 Td (old) Tj ET".as_slice(),
            ),
            (
                "out-of-range 8 Tr",
                b"BT /F1 12 Tf 8 Tr 10 10 Td (old) Tj ET".as_slice(),
            ),
        ] {
            let pdf = scanned_page_pdf(stream, Dictionary::new());
            let report: OcrTextVisibilityReport = serde_json::from_slice(
                &ocr_text_visibility_from_source(pdf.as_slice(), pdf.len() as u64, &[1], false)
                    .unwrap(),
            )
            .unwrap();
            let page = &report.pages[0];
            assert!(
                page.painted_text,
                "{label} must stay painted, never hidden mode 3"
            );
            assert!(
                !page.hidden_text,
                "{label} must not be read as hidden mode 3"
            );
            assert!(
                page.unsupported
                    .as_deref()
                    .is_some_and(|reason| reason.contains("Tr")),
                "{label} must report malformed Tr refusal, got {:?}",
                page.unsupported
            );

            let (source, mut incremental) = incremental_from_bytes(&pdf).unwrap();
            let page_id = PageTreeResolver::new(&incremental.previous_document)
                .unwrap()
                .page_id(&incremental.previous_document, 1)
                .unwrap();
            prepare_incremental_overlay_page(&mut incremental, page_id).unwrap();
            let err = strip_previous_ocr_text(
                &mut incremental,
                Some(&source as StructuralSource),
                page_id,
                StripHiddenText::All,
            )
            .err()
            .expect("strip_previous_ocr_text must refuse malformed Tr");
            assert_eq!(
                err.downcast_ref::<NativeError>().map(|e| e.code),
                Some(NativeErrorCode::InvalidRequest)
            );
        }

        // Hidden quote show (`"`) strips the show operator while retaining Tw and Tc spacing.
        let quote_pdf = scanned_page_pdf(b"BT /F1 12 Tf 3 Tr 1 2 (old) \" ET", Dictionary::new());
        assert_eq!(painted_and_hidden(&quote_pdf), (false, true));
        let ops = operators_after_strip(&quote_pdf);
        assert!(!ops.iter().any(|op| op == "\""));
        assert!(ops.iter().any(|op| op == "Tw"));
        assert!(ops.iter().any(|op| op == "Tc"));
    }

    #[test]
    fn visibility_evb_ocr_lines_are_opt_in_and_omitted_after_earlier_decode_failure() {
        let valid_stream = b"% EVB_VIEWER_OCR_LAYER_BEGIN\nq BT 3 Tr /EVBOcr_f_0_0 12 Tf 1 0 0 1 10 10 Tm <004F004B> Tj ET Q\n% EVB_VIEWER_OCR_LAYER_END\n";
        let unknown_cid_stream = b"% EVB_VIEWER_OCR_LAYER_BEGIN\nq BT 3 Tr /EVBOcr_astral 12 Tf 1 0 0 1 10 10 Tm [<00FF>] TJ ET Q\n% EVB_VIEWER_OCR_LAYER_END\n";

        let build_evb_pdf = |streams: &[&[u8]]| -> Vec<u8> {
            let mut doc = Document::load_mem(&blank_target_pdf(1)).unwrap();
            let page_id = doc.get_pages()[&1];
            let tesseract = add_tesseract_font(&mut doc);
            let companion_to_unicode = doc.add_object(Stream::new(
                Dictionary::new(),
                b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /EVB def /CMapType 2 def 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfchar <0001> <0041> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end".to_vec(),
            ));
            let companion_font = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type0",
                "BaseFont" => "Helvetica",
                "Encoding" => "Identity-H",
                "ToUnicode" => companion_to_unicode,
            });
            doc.get_dictionary_mut(page_id).unwrap().set(
                "Resources",
                dictionary! {
                    "Font" => dictionary! {
                        "EVBOcr_f_0_0" => tesseract,
                        "EVBOcr_astral" => companion_font,
                    },
                },
            );
            let content_refs: Vec<Object> = streams
                .iter()
                .map(|bytes| {
                    Object::Reference(
                        doc.add_object(Stream::new(Dictionary::new(), bytes.to_vec())),
                    )
                })
                .collect();
            doc.get_dictionary_mut(page_id)
                .unwrap()
                .set("Contents", Object::Array(content_refs));
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            bytes
        };

        let inspect = |pdf: &[u8], with_lines: bool| -> OcrPageTextVisibility {
            let report: OcrTextVisibilityReport = serde_json::from_slice(
                &ocr_text_visibility_from_source(pdf, pdf.len() as u64, &[1], with_lines).unwrap(),
            )
            .unwrap();
            report.pages.into_iter().next().unwrap()
        };

        let single_valid = build_evb_pdf(&[valid_stream]);
        let with_lines = inspect(&single_valid, true);
        assert!(with_lines.evb_ocr_layer);
        let lines = with_lines.evb_ocr_lines.as_ref().unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "OK");
        assert_eq!(lines[0].left, 10.0);
        assert_eq!(lines[0].baseline, 10.0);
        assert_eq!(lines[0].size, 12.0);

        // Caller flag false omits evbOcrLines while preserving evbOcrLayer.
        let without_lines = inspect(&single_valid, false);
        assert!(without_lines.evb_ocr_layer);
        assert_eq!(without_lines.evb_ocr_lines, None);

        // Earlier marked stream failing ToUnicode omits evbOcrLines for the entire page even when
        // a later marked stream is valid.
        let earlier_bad = build_evb_pdf(&[unknown_cid_stream, valid_stream]);
        let failed_page = inspect(&earlier_bad, true);
        assert!(failed_page.evb_ocr_layer);
        assert_eq!(failed_page.evb_ocr_lines, None);
    }

    #[test]
    fn layer_content_direct_encoding_matches_lopdf_content_encode_byte_for_byte() {
        let operations = vec![
            ContentOperation::new("q", vec![]),
            ContentOperation::new(
                "cm",
                vec![
                    Object::Real(1.0),
                    Object::Real(0.0),
                    Object::Real(-0.0),
                    Object::Real(1.0),
                    Object::Real(12.5),
                    Object::Real(34.25),
                ],
            ),
            ContentOperation::new("gs", vec![Object::Name(b"GS#1 a/b".to_vec())]),
            ContentOperation::new(
                "BDC",
                vec![
                    Object::Name(b"Span".to_vec()),
                    Object::Dictionary(dictionary! {
                        "ActualText" => Object::String(actual_text_utf16be("A😀B"), StringFormat::Hexadecimal),
                        "EVBOcrWord" => true,
                        "Count" => Object::Integer(-42),
                        "Empty" => Object::Null,
                        "Flag" => false,
                        "Ref" => Object::Reference((17, 2)),
                    }),
                ],
            ),
            ContentOperation::new("BT", vec![]),
            ContentOperation::new("Tr", vec![Object::Integer(3)]),
            ContentOperation::new(
                "Tf",
                vec![Object::Name(b"EVBOcr_f-0-0".to_vec()), Object::Real(12.0)],
            ),
            ContentOperation::new("Tz", vec![Object::Real(98.75)]),
            ContentOperation::new(
                "Tm",
                vec![
                    Object::Real(0.9999),
                    Object::Real(0.00001),
                    Object::Real(-0.00001),
                    Object::Real(1.0),
                    Object::Integer(0),
                    Object::Integer(i64::MIN),
                ],
            ),
            ContentOperation::new(
                "Tj",
                vec![Object::String(
                    vec![0x00, 0x41, 0xFE, 0xFF],
                    StringFormat::Hexadecimal,
                )],
            ),
            ContentOperation::new(
                "TJ",
                vec![Object::Array(vec![
                    Object::String(b"plain".to_vec(), StringFormat::Literal),
                    Object::Integer(-120),
                    Object::String(
                        b"(balanced) and )unbalanced( \\ \r\n".to_vec(),
                        StringFormat::Literal,
                    ),
                    Object::Real(15.0),
                    Object::String(vec![0x00, 0x20], StringFormat::Hexadecimal),
                    Object::Name(b"Name\x7F\xFF".to_vec()),
                ])],
            ),
            ContentOperation::new("ET", vec![]),
            ContentOperation::new("EMC", vec![]),
            ContentOperation::new("Q", vec![]),
        ];

        let expected = Content {
            operations: operations.as_slice(),
        }
        .encode()
        .unwrap();

        let mut layer = LayerContent::default();
        for op in operations {
            layer.push(op).unwrap();
        }
        assert_eq!(layer.bytes, expected);
    }

    fn normalize_pdf_ids_for_parity(bytes: &[u8]) -> Vec<u8> {
        let mut out = bytes.to_vec();
        let needle = b"/ID";
        let mut pos = 0;
        while pos + needle.len() < out.len() {
            if &out[pos..pos + needle.len()] == needle {
                if let Some(open_rel) = out[pos..].iter().position(|&b| b == b'[') {
                    let open = pos + open_rel;
                    if let Some(close_rel) = out[open..].iter().position(|&b| b == b']') {
                        for byte in &mut out[open + 1..open + close_rel] {
                            *byte = b'0';
                        }
                        pos = open + close_rel + 1;
                        continue;
                    }
                }
            }
            pos += 1;
        }
        out
    }

    fn write_layer_full_reference(
        base: &[u8],
        pages: &[(u32, Vec<u8>)],
        strip_mode: StripHiddenText,
    ) -> Vec<u8> {
        let mut source = SourcePdf::open_append_base(base, base.len() as u64).unwrap();
        let mut incremental = source.take_append_base().unwrap();
        let resolver = PageTreeResolver::new(&incremental.previous_document).unwrap();
        let mut font_cache = OcrFontCache::default();
        let entries: Vec<OcrTextLayerPage<usize>> = pages
            .iter()
            .enumerate()
            .map(|(idx, (page_number, _))| OcrTextLayerPage {
                page_number: *page_number,
                source: idx,
            })
            .collect();
        apply_ocr_text_layer_with_lookup(
            &mut incremental,
            Some(&source as StructuralSource),
            &OcrPageLookup::Full(resolver),
            &entries,
            &mut font_cache,
            strip_mode,
            |&idx| parse_ocr_page_layer(&pages[idx].1, &format!("{idx}")),
        )
        .unwrap();
        let revision = appended_revision_bytes(&mut incremental).unwrap();
        let mut out = base.to_vec();
        out.extend_from_slice(&revision);
        out
    }

    #[test]
    fn ocr_text_layer_loads_only_requested_pages_and_matches_full_bytes() {
        // 300-page PDF where page 1 has an indirect /Annots array of 200 annotations
        // and other pages have unrelated content/annotations that must stay unloaded.
        let mut doc = Document::load_mem(&blank_target_pdf(300)).unwrap();
        let page1_id = doc.get_pages()[&1];
        let mut annot_refs = Vec::with_capacity(200);
        for index in 0..200 {
            let annot_id = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
                "Contents" => Object::string_literal(format!("Note {index}")),
            });
            annot_refs.push(Object::Reference(annot_id));
        }
        let annots_array_id = doc.add_object(Object::Array(annot_refs));
        doc.get_dictionary_mut(page1_id)
            .unwrap()
            .set("Annots", Object::Reference(annots_array_id));
        let mut base = Vec::new();
        doc.save_to(&mut base).unwrap();

        let layer_p1 = word_layer("SparsePageOne");
        let expected =
            write_layer_full_reference(&base, &[(1, layer_p1.clone())], StripHiddenText::All);

        crate::pdf_source::reset_source_pdf_loaded_object_count();
        let mut sparse_out = base.clone();
        let page_count = ocr_text_layer_to_source(
            base.as_slice(),
            base.len() as u64,
            br#"{"pages":[{"pageNumber":1,"source":0}]}"#,
            |_| Ok(layer_p1.clone()),
            |rev| {
                sparse_out.extend_from_slice(rev);
                Ok(rev.to_vec())
            },
        )
        .unwrap();
        let loaded_one_shot = crate::pdf_source::source_pdf_loaded_object_count();
        assert_eq!(page_count, 300);
        assert!(
            loaded_one_shot < 40,
            "sparse ocr_text_layer_to_source loaded {loaded_one_shot} objects for 1 of 300 pages + 200 annots"
        );
        assert_eq!(
            normalize_pdf_ids_for_parity(&sparse_out),
            normalize_pdf_ids_for_parity(&expected),
            "sparse ocr_text_layer_to_source must match full load byte-for-byte (mod /ID)"
        );

        // Batched writer must also stay sparse and byte-equal.
        crate::pdf_source::reset_source_pdf_loaded_object_count();
        let mut batched_out = base.clone();
        let batched_pages = ocr_text_layer_to_source_batched(
            base.as_slice(),
            base.len() as u64,
            br#"{"pages":[{"pageNumber":1,"source":0}]}"#,
            |_| Ok(layer_p1.clone()),
            |offset, rev| {
                assert_eq!(offset as usize, batched_out.len());
                batched_out.extend_from_slice(rev);
                Ok(rev.to_vec())
            },
        )
        .unwrap();
        let loaded_batched = crate::pdf_source::source_pdf_loaded_object_count();
        assert_eq!(batched_pages, 300);
        assert!(
            loaded_batched < 40,
            "sparse ocr_text_layer_to_source_batched loaded {loaded_batched} objects"
        );
        assert_eq!(
            normalize_pdf_ids_for_parity(&batched_out),
            normalize_pdf_ids_for_parity(&expected),
            "sparse ocr_text_layer_to_source_batched must match full load byte-for-byte (mod /ID)"
        );

        // Second incremental write on page 200 must discover and reuse the
        // pre-existing BMP font from page 1 while still loading < 60 objects.
        let layer_p200 = word_layer("SparsePageTwoHundred");
        let expected_rev2 = write_layer_full_reference(
            &sparse_out,
            &[(200, layer_p200.clone())],
            StripHiddenText::All,
        );
        crate::pdf_source::reset_source_pdf_loaded_object_count();
        let mut rev2_out = sparse_out.clone();
        ocr_text_layer_to_source(
            sparse_out.as_slice(),
            sparse_out.len() as u64,
            br#"{"pages":[{"pageNumber":200,"source":0}]}"#,
            |_| Ok(layer_p200.clone()),
            |rev| {
                rev2_out.extend_from_slice(rev);
                Ok(rev.to_vec())
            },
        )
        .unwrap();
        let loaded_rev2 = crate::pdf_source::source_pdf_loaded_object_count();
        assert!(
            loaded_rev2 < 60,
            "sparse second-chunk OCR loaded {loaded_rev2} objects instead of staying bounded"
        );
        assert_eq!(
            normalize_pdf_ids_for_parity(&rev2_out),
            normalize_pdf_ids_for_parity(&expected_rev2),
            "sparse cross-page font reuse must match full load byte-for-byte (mod /ID)"
        );
        let rev2_doc = Document::load_mem(&rev2_out).unwrap();
        assert_eq!(count_font_objects(&rev2_doc), (1, 1, 1));

        // Strip increment on page 200 validates the 300-page tree while
        // skipping all 200 annotation dicts and untouched page contents.
        crate::pdf_source::reset_source_pdf_open_count();
        crate::pdf_source::reset_source_pdf_loaded_object_count();
        let strip_json = visibility::evb_ocr_strip_increment_json_from_source(
            rev2_out.as_slice(),
            rev2_out.len() as u64,
            &[200],
            StripHiddenText::All,
        )
        .unwrap();
        let loaded_strip = crate::pdf_source::source_pdf_loaded_object_count();
        assert_eq!(crate::pdf_source::source_pdf_open_count(), 0);
        assert!(
            loaded_strip < 340,
            "targeted strip-evb-ocr-increment loaded {loaded_strip} objects (should skip all 200 annots)"
        );
        let strip_report: serde_json::Value = serde_json::from_slice(&strip_json).unwrap();
        assert!(
            strip_report["stripIncrementBase64"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            "expected non-empty strip increment for OCR'd page 200"
        );
    }

    #[test]
    fn ocr_sparse_raw_scan_handles_hex_escaped_font_names_and_objstm_fallback() {
        // Hex-escaped /Glyph#4cessFont must trigger safe fallback and still
        // reuse the pre-existing font on another page.
        let rev1 = write_layers(&blank_target_pdf(4), &[(1, word_layer("FirstPage"))]);
        let needle = b"/GlyphLessFont";
        let pos = rev1
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("expected /GlyphLessFont in OCR output");
        let mut fake = Vec::with_capacity(rev1.len() + 2);
        fake.extend_from_slice(&rev1[..pos]);
        fake.extend_from_slice(b"/Glyph#4cessFont");
        fake.extend_from_slice(&rev1[pos + needle.len()..]);
        assert!(
            scan_raw_pdf_for_ocr_fonts(&fake.as_slice(), fake.len() as u64).is_none(),
            "hex-escaped GlyphLessFont must trigger full-load fallback"
        );

        // Ordinary spaces in font names (/Times#20New#20Roman) must NOT trigger fallback.
        let plain =
            b"%PDF-1.5\n1 0 obj\n<< /Type /Font /BaseFont /Times#20New#20Roman >>\nendobj\n";
        assert_eq!(
            scan_raw_pdf_for_ocr_fonts(&plain.as_slice(), plain.len() as u64),
            Some(BTreeSet::new()),
            "unrelated hex-escaped font name must not trigger fallback"
        );

        // /ObjStm must trigger safe fallback.
        let objstm = b"%PDF-1.5\n1 0 obj\n<< /Type /ObjStm /N 1 /First 5 >>\nendobj\n";
        assert!(
            scan_raw_pdf_for_ocr_fonts(&objstm.as_slice(), objstm.len() as u64).is_none(),
            "/ObjStm must trigger full-load fallback"
        );

        // Xref-stream PDF with cross-page font reuse must match full load byte-for-byte.
        let xref_base = blank_target_pdf_xref_stream(8);
        let xref_rev1 = write_layers(&xref_base, &[(1, word_layer("XrefOne"))]);
        let layer_p5 = word_layer("XrefFive");
        let expected_xref =
            write_layer_full_reference(&xref_rev1, &[(5, layer_p5.clone())], StripHiddenText::All);
        let mut actual_xref = xref_rev1.clone();
        ocr_text_layer_to_source(
            xref_rev1.as_slice(),
            xref_rev1.len() as u64,
            br#"{"pages":[{"pageNumber":5,"source":0}]}"#,
            |_| Ok(layer_p5.clone()),
            |rev| {
                actual_xref.extend_from_slice(rev);
                Ok(rev.to_vec())
            },
        )
        .unwrap();
        assert_eq!(
            normalize_pdf_ids_for_parity(&actual_xref),
            normalize_pdf_ids_for_parity(&expected_xref)
        );
    }

    #[test]
    fn ocr_sparse_raw_scan_falls_back_on_embedded_obj_header_and_reuses_font() {
        // A literal string or comment containing `99 0 obj` inside a pre-existing
        // Type0 GlyphLessFont dictionary must not fool the raw scanner into
        // skipping the real enclosing font object and duplicating the font.
        let mut rev1_doc = Document::load_mem(&write_layers(
            &blank_target_pdf(4),
            &[(1, word_layer("One"))],
        ))
        .unwrap();
        let type0_id = rev1_doc
            .objects
            .iter()
            .find_map(|(&id, obj)| {
                obj.as_dict()
                    .ok()
                    .filter(|d| {
                        font_dict_name(d, b"Subtype") == Some(b"Type0".as_slice())
                            && font_dict_name(d, b"BaseFont") == Some(b"GlyphLessFont".as_slice())
                    })
                    .map(|_| id)
            })
            .expect("expected Type0 GlyphLessFont");
        // Splice a valid PDF comment `% 99 0 obj` before `/BaseFont /GlyphLessFont`
        // inside the Type0 indirect object and adjust xref offsets so the font
        // dictionary stays bit-for-bit identical for full fingerprint reuse while
        // the raw byte scanner sees an ambiguous nested `N G obj` header.
        let mut raw = Vec::new();
        rev1_doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        rev1_doc.save_to(&mut raw).unwrap();
        let obj_header = format!("{} {} obj", type0_id.0, type0_id.1);
        let obj_pos = raw
            .windows(obj_header.len())
            .enumerate()
            .find_map(|(i, w)| {
                (w == obj_header.as_bytes() && (i == 0 || matches!(raw[i - 1], b'\n' | b'\r')))
                    .then_some(i)
            })
            .expect("serialized PDF must contain Type0 indirect object header");
        let after_obj = &raw[obj_pos..];
        let basefont_rel = after_obj
            .windows(b"/BaseFont".len())
            .position(|w| w == b"/BaseFont")
            .expect("Type0 object must contain /BaseFont");
        let endobj_rel = after_obj
            .windows(b"endobj".len())
            .position(|w| w == b"endobj")
            .expect("Type0 object must end with endobj");
        assert!(basefont_rel < endobj_rel);
        let insert_pos = obj_pos + basefont_rel;
        let comment = b"\n% 99 0 obj\n";
        let mut base = Vec::with_capacity(raw.len() + comment.len());
        base.extend_from_slice(&raw[..insert_pos]);
        base.extend_from_slice(comment);
        base.extend_from_slice(&raw[insert_pos..]);
        let xref_pos = base
            .windows(b"xref".len())
            .enumerate()
            .rev()
            .find_map(|(i, w)| {
                (w == b"xref"
                    && (i == 0 || matches!(base[i - 1], b'\n' | b'\r'))
                    && matches!(base.get(i + 4), Some(b'\n' | b'\r' | b' ')))
                .then_some(i)
            })
            .expect("serialized PDF must contain xref table");
        let trailer_pos = base[xref_pos..]
            .windows(b"trailer".len())
            .position(|w| w == b"trailer")
            .map(|rel| xref_pos + rel)
            .expect("serialized PDF must contain trailer");
        let mut cursor = xref_pos;
        while cursor < trailer_pos {
            let line_end = base[cursor..trailer_pos]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(trailer_pos, |rel| cursor + rel);
            if line_end - cursor >= 18
                && base[cursor + 10] == b' '
                && &base[cursor + 16..cursor + 18] == b" n"
            {
                if let Some(off) = std::str::from_utf8(&base[cursor..cursor + 10])
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    if off > insert_pos {
                        let updated = format!("{:010}", off + comment.len());
                        base[cursor..cursor + 10].copy_from_slice(updated.as_bytes());
                    }
                }
            }
            cursor = line_end + 1;
        }
        let startxref_pos = base[trailer_pos..]
            .windows(b"startxref".len())
            .position(|w| w == b"startxref")
            .map(|rel| trailer_pos + rel)
            .expect("serialized PDF must contain startxref");
        base.truncate(startxref_pos);
        base.extend_from_slice(format!("startxref\n{xref_pos}\n%%EOF\n").as_bytes());
        assert!(
            Document::load_mem(&base).is_ok(),
            "mutated PDF with comment in Type0 object must remain valid"
        );
        let fake_pos = base
            .windows(b"% 99 0 obj".len())
            .position(|w| w == b"% 99 0 obj")
            .expect("serialized PDF must contain % 99 0 obj");
        let after_fake = &base[fake_pos..];
        let font_rel = after_fake
            .windows(b"GlyphLessFont".len())
            .position(|w| w == b"GlyphLessFont")
            .expect("GlyphLessFont must follow % 99 0 obj in the Type0 font object");
        let endobj_rel = after_fake
            .windows(b"endobj".len())
            .position(|w| w == b"endobj")
            .expect("Type0 font object must end with endobj");
        assert!(
            font_rel < endobj_rel,
            "% 99 0 obj must precede GlyphLessFont within the same indirect object"
        );

        assert!(
            scan_raw_pdf_for_ocr_fonts(&base.as_slice(), base.len() as u64).is_none(),
            "ambiguous nested `N G obj` inside a GlyphLessFont object must fall back safely"
        );

        let layer_p3 = word_layer("Three");
        let expected =
            write_layer_full_reference(&base, &[(3, layer_p3.clone())], StripHiddenText::All);
        let mut actual = base.clone();
        ocr_text_layer_to_source(
            base.as_slice(),
            base.len() as u64,
            br#"{"pages":[{"pageNumber":3,"source":0}]}"#,
            |_| Ok(layer_p3.clone()),
            |rev| {
                actual.extend_from_slice(rev);
                Ok(rev.to_vec())
            },
        )
        .unwrap();
        assert_eq!(
            normalize_pdf_ids_for_parity(&actual),
            normalize_pdf_ids_for_parity(&expected),
            "fallback must reuse the existing font and match full load byte-for-byte"
        );
        let actual_doc = Document::load_mem(&actual).unwrap();
        assert_eq!(count_font_objects(&actual_doc), (1, 1, 1));
    }

    #[test]
    fn ocr_strip_increment_loads_inherited_indirect_resources_without_parent_pointer() {
        // Page 1 omits `/Parent` and inherits an indirect `/Resources` dictionary
        // containing an opaque full-page raster scan covering foreign hidden text.
        // Sparse strip must pass the resolved `/Kids` ancestors so `PageCover`
        // loads the inherited indirect `/Resources` and matches full load.
        let mut doc = Document::with_version("1.5");
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 200,
                "Height" => 200,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![128u8; 200 * 200],
        ));
        let inherited_res_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
            "XObject" => dictionary! { "Im0" => image_id },
        });
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"BT /F1 12 Tf 3 Tr 72 720 Td (HiddenUnderScan) Tj ET\nq 612 0 0 792 0 0 cm /Im0 Do Q"
                .to_vec(),
        ));
        // Deliberately omit `/Parent` on the page leaf so only `/Kids` links it.
        let page1_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
        });
        let pages_id = doc.add_object(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page1_id.into()],
            "Count" => 1,
            "Resources" => inherited_res_id,
        });
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut base = Vec::new();
        doc.save_to(&mut base).unwrap();

        // Full reference strip increment.
        let mut full_source = SourcePdf::open(base.as_slice(), base.len() as u64).unwrap();
        let mut full_inc = full_source.take_append_base().unwrap();
        let resolver = PageTreeResolver::validated(&full_inc.previous_document).unwrap();
        let full_page_id = resolver.page_id(&full_inc.previous_document, 1).unwrap();
        full_inc
            .opt_clone_object_to_new_document(full_page_id)
            .unwrap();
        crate::ocr_layer_contents::strip_previous_ocr_text(
            &mut full_inc,
            Some(&full_source as StructuralSource),
            full_page_id,
            StripHiddenText::All,
        )
        .unwrap();
        let expected_rev = appended_revision_bytes(&mut full_inc).unwrap();

        crate::pdf_source::reset_source_pdf_open_count();
        let strip_json = visibility::evb_ocr_strip_increment_json_from_source(
            base.as_slice(),
            base.len() as u64,
            &[1],
            StripHiddenText::All,
        )
        .unwrap();
        assert_eq!(
            crate::pdf_source::source_pdf_open_count(),
            0,
            "expected sparse strip path without full SourcePdf::open fallback"
        );
        let report: serde_json::Value = serde_json::from_slice(&strip_json).unwrap();
        let b64 = report["stripIncrementBase64"]
            .as_str()
            .expect("stripIncrementBase64 must be present");
        let actual_rev =
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64).unwrap();
        assert_eq!(
            normalize_pdf_ids_for_parity(&actual_rev),
            normalize_pdf_ids_for_parity(&expected_rev),
            "sparse strip with missing /Parent + inherited indirect /Resources must match full load"
        );
    }

    #[test]
    fn ocr_sparse_handles_encrypted_damaged_objstm_incremental_clashes_and_ocg() {
        // 1. Encrypted PDF (indirect /Encrypt) is refused identically on both
        //    write and strip paths.
        {
            let mut doc = Document::load_mem(&blank_target_pdf(2)).unwrap();
            let encrypt_id = doc.add_object(dictionary! {
                "Filter" => "Standard",
                "V" => 2,
                "R" => 3,
                "Length" => 128,
                "P" => -4,
                "O" => Object::string_literal(vec![0u8; 32]),
                "U" => Object::string_literal(vec![0u8; 32]),
            });
            doc.trailer.set("Encrypt", encrypt_id);
            let mut encrypted = Vec::new();
            doc.save_to(&mut encrypted).unwrap();

            let write_err = ocr_text_layer_to_source(
                encrypted.as_slice(),
                encrypted.len() as u64,
                br#"{"pages":[{"pageNumber":1,"source":0}]}"#,
                |_| Ok(word_layer("Secret")),
                |rev| Ok(rev.to_vec()),
            )
            .expect_err("encrypted PDF must be rejected by ocr_text_layer_to_source");
            assert_eq!(
                write_err
                    .downcast_ref::<evb_native_support::NativeError>()
                    .map(|e| e.code),
                Some(evb_native_support::NativeErrorCode::Encrypted)
            );

            let strip_err = visibility::evb_ocr_strip_increment_json_from_source(
                encrypted.as_slice(),
                encrypted.len() as u64,
                &[1],
                StripHiddenText::All,
            )
            .expect_err(
                "encrypted PDF must be rejected by evb_ocr_strip_increment_json_from_source",
            );
            assert_eq!(
                strip_err
                    .downcast_ref::<evb_native_support::NativeError>()
                    .map(|e| e.code),
                Some(evb_native_support::NativeErrorCode::NeedsPassword)
            );
        }

        // 2. Damaged xref and bytes before %PDF- header fall back cleanly and fail
        //    identically to full open_append_base.
        {
            let valid = blank_target_pdf(2);
            let mut garbage_prefix = b"JUNK".to_vec();
            garbage_prefix.extend_from_slice(&valid);
            assert!(ocr_text_layer_to_source(
                garbage_prefix.as_slice(),
                garbage_prefix.len() as u64,
                br#"{"pages":[{"pageNumber":1,"source":0}]}"#,
                |_| Ok(word_layer("Prefix")),
                |rev| Ok(rev.to_vec()),
            )
            .is_err());

            let mut damaged_xref = valid.clone();
            if let Some(pos) = damaged_xref.windows(9).position(|w| w == b"startxref") {
                damaged_xref.truncate(pos + 10);
                damaged_xref.extend_from_slice(b"99999999\n%%EOF\n");
            }
            assert!(ocr_text_layer_to_source(
                damaged_xref.as_slice(),
                damaged_xref.len() as u64,
                br#"{"pages":[{"pageNumber":1,"source":0}]}"#,
                |_| Ok(word_layer("Corrupt")),
                |rev| Ok(rev.to_vec()),
            )
            .is_err());
        }

        // 3. Object stream (/ObjStm) PDF with an OCR font stored inside an object
        //    stream falls back cleanly and reuses the font byte-for-byte identically.
        {
            let rev1 = write_layers(&blank_target_pdf(4), &[(1, word_layer("ObjStmOne"))]);
            let mut doc = Document::load_mem(&rev1).unwrap();
            let mut objstm_pdf = Vec::new();
            doc.save_modern(&mut objstm_pdf).unwrap();
            assert!(
                objstm_pdf.windows(7).any(|w| w == b"/ObjStm"),
                "save_modern should produce /ObjStm"
            );

            let layer_p3 = word_layer("ObjStmThree");
            let expected = write_layer_full_reference(
                &objstm_pdf,
                &[(3, layer_p3.clone())],
                StripHiddenText::All,
            );
            let mut actual = objstm_pdf.clone();
            ocr_text_layer_to_source(
                objstm_pdf.as_slice(),
                objstm_pdf.len() as u64,
                br#"{"pages":[{"pageNumber":3,"source":0}]}"#,
                |_| Ok(layer_p3.clone()),
                |rev| {
                    actual.extend_from_slice(rev);
                    Ok(rev.to_vec())
                },
            )
            .unwrap();
            assert_eq!(
                normalize_pdf_ids_for_parity(&actual),
                normalize_pdf_ids_for_parity(&expected),
                "object-stream PDF must match full load byte-for-byte"
            );
            assert_eq!(
                count_font_objects(&Document::load_mem(&actual).unwrap()),
                (1, 1, 1)
            );
        }

        // 4. Incremental PDF with astral companion font reuse + repeat OCR on
        //    the same page and another page matches full load byte-for-byte.
        {
            let astral = word_layer("Hi \u{1F600}");
            let rev1 = write_layers(&blank_target_pdf(4), &[(1, astral.clone())]);
            let expected_rev2 =
                write_layer_full_reference(&rev1, &[(3, astral.clone())], StripHiddenText::All);
            let mut actual_rev2 = rev1.clone();
            ocr_text_layer_to_source(
                rev1.as_slice(),
                rev1.len() as u64,
                br#"{"pages":[{"pageNumber":3,"source":0}]}"#,
                |_| Ok(astral.clone()),
                |rev| {
                    actual_rev2.extend_from_slice(rev);
                    Ok(rev.to_vec())
                },
            )
            .unwrap();
            assert_eq!(
                normalize_pdf_ids_for_parity(&actual_rev2),
                normalize_pdf_ids_for_parity(&expected_rev2),
                "sparse astral companion font reuse across incremental revisions must match full load"
            );
        }

        // 5. Font name clash (`/EVBOcr_f_0_0` already in page's indirect `/Font`
        //    and on an unread page with high object IDs) + Catalog `/OCProperties`
        //    with `/OC` XObject on a PDF 1.4 file upgraded to 1.5 for ActualText.
        {
            let mut doc = Document::with_version("1.4");
            let pages_id = doc.new_object_id();
            let existing_font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let p1_fonts_id = doc.add_object(dictionary! {
                "EVBOcr_f_0_0" => existing_font_id,
            });
            let ocg_id = doc.add_object(dictionary! {
                "Type" => "OCG",
                "Name" => Object::string_literal("Watermark"),
            });
            let oc_props_id = doc.add_object(dictionary! {
                "OCGs" => vec![ocg_id.into()],
                "D" => dictionary! { "BaseState" => "ON" },
            });
            let oc_image_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 200,
                    "Height" => 200,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                    "OC" => ocg_id,
                },
                vec![128u8; 200 * 200],
            ));
            let p1_content_id = doc.add_object(Stream::new(
                Dictionary::new(),
                b"BT /EVBOcr_f_0_0 12 Tf 72 720 Td (KeepVisible) Tj ET\nq 612 0 0 792 0 0 cm /ImOC Do Q"
                    .to_vec(),
            ));
            let p1_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "Font" => p1_fonts_id,
                    "XObject" => dictionary! { "ImOC" => oc_image_id },
                },
                "Contents" => p1_content_id,
            });
            // Unread page 2 with a high object ID font using the same resource name.
            let unread_high_font_id = (500u32, 0u16);
            doc.max_id = 500;
            doc.objects.insert(
                unread_high_font_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Courier",
                }),
            );
            let p2_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "EVBOcr_f_0_0" => unread_high_font_id },
                },
            });
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![p1_id.into(), p2_id.into()],
                    "Count" => 2,
                }),
            );
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
                "OCProperties" => oc_props_id,
            });
            doc.trailer.set("Root", catalog_id);
            doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
            let mut base = Vec::new();
            doc.save_to(&mut base).unwrap();
            assert!(base.starts_with(b"%PDF-1.4"));

            // BMP word clashes with /EVBOcr_f_0_0 while RTL astral word emits
            // /ActualText and upgrades the PDF 1.4 catalog to /Version /1.5.
            let layer_p1 = serde_json::to_vec(&serde_json::json!({
                "rasterWidthPx": 612,
                "rasterHeightPx": 792,
                "blocks": [{"lines": [{
                    "bbox": [20, 80, 260, 100],
                    "direction": "ltr",
                    "words": [
                        {"text": "Hello", "bbox": [20, 80, 120, 100], "direction": "ltr", "spaceAfter": true},
                        {"text": "A\u{10900}\u{1F600}Z", "bbox": [130, 80, 260, 100], "direction": "rtl", "spaceAfter": false}
                    ],
                }]}],
            }))
            .unwrap();
            let expected =
                write_layer_full_reference(&base, &[(1, layer_p1.clone())], StripHiddenText::All);
            let mut actual = base.clone();
            ocr_text_layer_to_source(
                base.as_slice(),
                base.len() as u64,
                br#"{"pages":[{"pageNumber":1,"source":0}]}"#,
                |_| Ok(layer_p1.clone()),
                |rev| {
                    actual.extend_from_slice(rev);
                    Ok(rev.to_vec())
                },
            )
            .unwrap();
            assert_eq!(
                normalize_pdf_ids_for_parity(&actual),
                normalize_pdf_ids_for_parity(&expected),
                "sparse write with /EVBOcr_f_0_0 clash, unread high IDs, and catalog /OCProperties must match full load"
            );
            let out_doc = Document::load_mem(&actual).unwrap();
            // Catalog /OCProperties and /Version /1.5 are both intact.
            let out_catalog = out_doc.catalog().unwrap();
            assert_eq!(
                out_catalog.get(b"Version").and_then(Object::as_name).ok(),
                Some(b"1.5".as_slice())
            );
            assert_eq!(
                out_catalog
                    .get(b"OCProperties")
                    .and_then(Object::as_reference)
                    .ok(),
                Some(oc_props_id)
            );
            // Existing /EVBOcr_f_0_0 on page 1 was preserved, and unread high-ID font on page 2 was untouched.
            let out_p1_res = out_doc
                .dereference(
                    out_doc
                        .get_dictionary(p1_id)
                        .unwrap()
                        .get(b"Resources")
                        .unwrap(),
                )
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            let out_p1_fonts = out_doc
                .dereference(out_p1_res.get(b"Font").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            assert_eq!(
                out_p1_fonts
                    .get(b"EVBOcr_f_0_0")
                    .and_then(Object::as_reference)
                    .ok(),
                Some(existing_font_id)
            );
            assert!(out_p1_fonts.has(b"EVBOcr_f_0_0_1"));
            assert_eq!(
                out_doc
                    .get_dictionary(unread_high_font_id)
                    .unwrap()
                    .get(b"BaseFont")
                    .and_then(Object::as_name)
                    .ok(),
                Some(b"Courier".as_slice())
            );
        }
    }
}
