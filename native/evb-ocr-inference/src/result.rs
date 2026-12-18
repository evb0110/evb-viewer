// Modified by EVB Viewer for in-memory page inference. See ../README.md.
//! Page result hierarchy (Tesseract PageIterator/ResultIterator levels): page -> block ->
//! paragraph -> line -> word -> symbol. Layout analysis (the `page` modules) PRODUCES this; the output
//! renderers (txt/TSV/hOCR/ALTO/PDF), the CLI and the C ABI CONSUME it.
//!
//! Contract: fields are only ever extended by ADDING (the meaning of existing fields does not change).
//! Coordinates are in original image pixels, top-left origin, `right`/`bottom` exclusive (identical to
//! left/top/width/height in Tesseract TSV: width = right - left).
//!
//! ## Order and structure rules (same as Tesseract `PAGE_RES`)
//! - Blocks in page reading order; a block's lines from top to bottom; **a line's words are
//!   always in left-to-right (geometric) order**, also on RTL (Arabic/Hebrew) lines. A word's
//!   symbols are also left to right (Tesseract `box_word` / `best_choice` order). Conversion to reading
//!   order (bidi) is done bit-exact by [`iter::ResultIter`] with Tesseract `ResultIterator`.
//! - A paragraph is the `ROW::para()` identity in Tesseract: lines in the same paragraph come consecutively.
//!   If paragraph detection was not done (`para() == nullptr`) all lines of the block are one paragraph.
//! - A block with no lines (Tesseract `row_res_list` empty) is visited once in the iterator as an "empty block";
//!   a block that has lines but no words is skipped entirely.
//! - Non-text blocks (image/line) contain **one line, one word (" "),
//!   one symbol (" ")** after recognition in Tesseract (bbox = block box, certainty = -1 → conf 95); the renderer must preserve this,
//!   TSV/ALTO/hOCR outputs rely on this fake word.
//! - The `certainty` fields are Tesseract `WERD_CHOICE::certainty()` (word) and `certainty(i)` (symbol)
//!   values; `confidence` = `clamp(100 + 5 * certainty, 0, 100)` (f32 arithmetic).
//!   [`WordResult::set_certainty`] / [`SymbolResult::set_certainty`] fill both together.
//! - Unicode normalization: Tesseract does no normalization on output; the symbol text is the
//!   string in the unicharset (normalized to NFC during training). The `text` fields must be filled as is; the output
//!   renderers do not touch it either (only LRM/RLM marks are added in RTL).
pub mod iter;

/// Axis-aligned box (pixels, top-left origin, right/bottom exclusive).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BBox {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}
impl BBox {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> BBox {
        BBox {
            left,
            top,
            right,
            bottom,
        }
    }
}

/// Tesseract PolyBlockType equivalent. `Image` = PT_FLOWING_IMAGE, `Line` = PT_HORZ_LINE.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlockKind {
    #[default]
    FlowingText,
    HeadingText,
    PullOutText,
    Equation,
    Table,
    VerticalText,
    Caption,
    Image,
    Line,
    Noise,
    // --- used by the renderers ---
    /// PT_UNKNOWN
    Unknown,
    /// PT_INLINE_EQUATION
    InlineEquation,
    /// PT_HEADING_IMAGE
    HeadingImage,
    /// PT_PULLOUT_IMAGE
    PullOutImage,
    /// PT_VERT_LINE
    VertLine,
}

impl BlockKind {
    /// Tesseract `PolyBlockType` numeric value (publictypes.h).
    pub fn poly_type(self) -> i32 {
        match self {
            BlockKind::Unknown => 0,
            BlockKind::FlowingText => 1,
            BlockKind::HeadingText => 2,
            BlockKind::PullOutText => 3,
            BlockKind::Equation => 4,
            BlockKind::InlineEquation => 5,
            BlockKind::Table => 6,
            BlockKind::VerticalText => 7,
            BlockKind::Caption => 8,
            BlockKind::Image => 9,
            BlockKind::HeadingImage => 10,
            BlockKind::PullOutImage => 11,
            BlockKind::Line => 12,
            BlockKind::VertLine => 13,
            BlockKind::Noise => 14,
        }
    }
    /// From the `PolyBlockType` number (unknown values `Unknown`).
    pub fn from_poly_type(t: i32) -> BlockKind {
        match t {
            1 => BlockKind::FlowingText,
            2 => BlockKind::HeadingText,
            3 => BlockKind::PullOutText,
            4 => BlockKind::Equation,
            5 => BlockKind::InlineEquation,
            6 => BlockKind::Table,
            7 => BlockKind::VerticalText,
            8 => BlockKind::Caption,
            9 => BlockKind::Image,
            10 => BlockKind::HeadingImage,
            11 => BlockKind::PullOutImage,
            12 => BlockKind::Line,
            13 => BlockKind::VertLine,
            14 => BlockKind::Noise,
            _ => BlockKind::Unknown,
        }
    }
    /// `PTIsTextType` (PT_EQUATION does not count as text, PT_INLINE_EQUATION does).
    pub fn is_text(self) -> bool {
        matches!(
            self,
            BlockKind::FlowingText
                | BlockKind::HeadingText
                | BlockKind::PullOutText
                | BlockKind::Table
                | BlockKind::VerticalText
                | BlockKind::Caption
                | BlockKind::InlineEquation
        )
    }
    /// `PTIsImageType`
    pub fn is_image(self) -> bool {
        matches!(
            self,
            BlockKind::Image | BlockKind::HeadingImage | BlockKind::PullOutImage
        )
    }
    /// `PTIsLineType`
    pub fn is_line(self) -> bool {
        matches!(self, BlockKind::Line | BlockKind::VertLine)
    }
}

/// Tesseract `Orientation` (the page's "up" direction; from the block's re-rotation).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    PageUp = 0,
    PageRight = 1,
    PageDown = 2,
    PageLeft = 3,
}

/// Tesseract `WritingDirection`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WritingDirection {
    #[default]
    LeftToRight = 0,
    RightToLeft = 1,
    TopToBottom = 2,
}

/// Tesseract `TextlineOrder`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextlineOrder {
    LeftToRight = 0,
    RightToLeft = 1,
    #[default]
    TopToBottom = 2,
}

/// Tesseract `ParagraphJustification`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Justification {
    #[default]
    Unknown = 0,
    Left = 1,
    Center = 2,
    Right = 3,
}

/// Tesseract `ScriptPos` (WERD_CHOICE::BlobPosition).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScriptPos {
    #[default]
    Normal = 0,
    Subscript = 1,
    Superscript = 2,
    Dropcap = 3,
}

/// Word font information (only the legacy classifier fills it; `None` for LSTM).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontAttributes {
    pub name: String,
    pub bold: bool,
    pub italic: bool,
    pub underlined: bool,
    pub monospace: bool,
    pub serif: bool,
    /// FontInfo::universal_id
    pub font_id: i32,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub width: i32,
    pub height: i32,
    /// Tesseract `SourceResolution` (dpi); the estimated value if unknown
    pub dpi: i32,
    /// the page's blocks in reading order
    pub blocks: Vec<Block>,
    // --- used by the renderers ---
    /// Sub-rectangle recognized with `SetRectangle` (in original coordinates). `None` = whole image
    /// (0, 0, width, height). The TSV/hOCR/ALTO/PAGE page lines use this; the box outputs
    /// convert the y axis with `height` (full image height).
    pub rect: Option<BBox>,
    /// Tesseract `thresholder_->GetScaledYResolution()` (= scale * yres); used in the font
    /// point-size computation (`WordFontAttributes` pointsize). If 0, `dpi` is used.
    pub scaled_yres: i32,
    /// Resolution AutoPageSeg estimated from the text size (Tesseract `pagesegmain.cpp`: if the source
    /// resolution has dropped to 70, "Estimating resolution as N"); 0 = no estimate or AutoPageSeg
    /// did not run (PSM 5-10, 13).
    pub estimated_resolution: i32,
}

#[derive(Clone, Debug, Default)]
pub struct Block {
    pub bbox: BBox,
    pub kind: BlockKind,
    pub paragraphs: Vec<Paragraph>,
    // --- used by the renderers: PageIterator::Orientation ---
    pub orientation: Orientation,
    pub writing_direction: WritingDirection,
    pub textline_order: TextlineOrder,
    /// radians; Tesseract `-skew.angle()`
    pub deskew_angle: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Paragraph {
    pub bbox: BBox,
    /// whether left to right (false for RTL paragraphs). Informational: the iterator and the output
    /// renderers compute the paragraph direction from the word directions as Tesseract does ([`Paragraph::is_ltr`]).
    pub ltr: bool,
    pub lines: Vec<TextLine>,
    // --- used by the renderers: PageIterator::ParagraphInfo (defaults if no model) ---
    pub justification: Justification,
    pub is_list_item: bool,
    pub is_crown: bool,
    pub first_line_indent: i32,
}

#[derive(Clone, Debug, Default)]
pub struct TextLine {
    pub bbox: BBox,
    /// baseline: y = slope * x + offset (for hOCR `baseline`), in original coordinates
    pub baseline_slope: f32,
    pub baseline_offset: f32,
    /// Tesseract `ROW::x_height()` (in internal scale; the scale is usually 1 for LSTM)
    pub x_height: f32,
    /// Tesseract `ROW::ascenders()` (the rise above the x-height, positive)
    pub ascender: f32,
    /// Tesseract `ROW::descenders()` (NEGATIVE value)
    pub descender: f32,
    pub words: Vec<WordResult>,
    // --- used by the renderers ---
    /// `PageIterator::Baseline(RIL_TEXTLINE)`: (x1, y1, x2, y2) integer endpoints, in original
    /// coordinates. If `None`, it is derived from slope/offset and the bbox.
    pub baseline: Option<[i32; 4]>,
}

#[derive(Clone, Debug, Default)]
pub struct WordResult {
    pub bbox: BBox,
    pub text: String,
    /// Tesseract TSV `conf` (0..100)
    pub confidence: f32,
    /// language code (which sub-model recognized the word in a multi-language model), e.g. "eng"
    pub lang: String,
    /// Tesseract permuter (NO_PERM, TOP_CHOICE_PERM, SYSTEM_DAWG_PERM ...)
    pub permuter: u8,
    pub symbols: Vec<SymbolResult>,
    // --- used by the renderers ---
    /// `WERD_CHOICE::certainty()` (the line/paragraph/block confidences are the average of this)
    pub certainty: f32,
    /// `PageIterator::Baseline(RIL_WORD)`: the line baseline at the left/right of the word box
    /// (x1, y1, x2, y2). If `None`, it is derived from the line baseline.
    pub baseline: Option<[i32; 4]>,
    /// `WERD::space()`: number of blanks before the word (`preserve_interword_spaces`, BlanksBeforeWord)
    pub blanks_before: i32,
    /// legacy font information (LSTM: None)
    pub font: Option<FontAttributes>,
    /// `WERD_RES::small_caps`
    pub small_caps: bool,
    /// `WERD_RES::CTC_symbol_choices` (lstm_choice_mode=2 hOCR, ChoiceIterator): for each symbol
    /// (timestep group) the (text, score) pairs — raw values, space filter not applied.
    pub lstm_choices: Vec<Vec<(String, f32)>>,
    /// `WERD_RES::segmented_timesteps` (lstm_choice_mode=1 hOCR): symbol -> timestep -> (text, probability)
    pub lstm_timesteps: Vec<Vec<Vec<(String, f32)>>>,
}

#[derive(Clone, Debug, Default)]
pub struct SymbolResult {
    pub bbox: BBox,
    pub text: String,
    pub confidence: f32,
    /// lstm_choice_mode alternatives: (text, confidence) — Tesseract `ChoiceIterator` output
    /// in (GetUTF8Text, Confidence) order.
    pub choices: Vec<(String, f32)>,
    // --- used by the renderers ---
    /// `WERD_CHOICE::certainty(i)`
    pub certainty: f32,
    /// unicharset direction (`UNICHARSET::Direction`, ICU UCharDirection: 0=L, 1=R, 2=EN, 3=ES, 4=ET,
    /// 5=AN, 6=CS, 10=ON, 13=AL ...). If `None`, it is approximated from the first code point of the text
    /// ([`iter::unicode_direction`]); for bit-exactness the model's unicharset value must be provided.
    pub direction: Option<u8>,
    /// `WERD_CHOICE::BlobPosition(i)`
    pub script_pos: ScriptPos,
}

impl WordResult {
    /// Sets `certainty` and the `confidence` derived from it together (Tesseract `Confidence(RIL_WORD)`).
    pub fn set_certainty(&mut self, c: f32) {
        self.certainty = c;
        self.confidence = certainty_to_conf(c);
    }
}

impl SymbolResult {
    /// Sets `certainty` and the `confidence` derived from it together (`Confidence(RIL_SYMBOL)`).
    pub fn set_certainty(&mut self, c: f32) {
        self.certainty = c;
        self.confidence = certainty_to_conf(c);
    }
}

/// `ClipToRange(100 + 5 * certainty, 0.0f, 100.0f)` (f32; FMA on aarch64 as in the Tesseract build).
pub fn certainty_to_conf(c: f32) -> f32 {
    (if crate::act::fma_contract() {
        5.0_f32.mul_add(c, 100.0)
    } else {
        5.0 * c + 100.0
    })
    .clamp(0.0, 100.0)
}

impl Paragraph {
    /// Tesseract `ResultIterator::CurrentParagraphIsLtr` (from the word directions).
    pub fn is_ltr(&self) -> bool {
        iter::paragraph_is_ltr(self)
    }
}

impl Page {
    /// Tesseract `GetUTF8Text` format: words separated by spaces, lines by '\n', a blank line between paragraphs.
    /// (The exact format rules are in the output renderers; this is just a convenience.)
    pub fn text(&self) -> String {
        let mut s = String::new();
        for b in &self.blocks {
            for p in &b.paragraphs {
                for l in &p.lines {
                    let line: Vec<&str> = l.words.iter().map(|w| w.text.as_str()).collect();
                    s.push_str(&line.join(" "));
                    s.push('\n');
                }
                s.push('\n');
            }
        }
        s
    }
    /// The recognized rectangle (`rect` or the whole image).
    pub fn rect(&self) -> BBox {
        self.rect.unwrap_or(BBox {
            left: 0,
            top: 0,
            right: self.width,
            bottom: self.height,
        })
    }
    /// The resolution used in the font point-size computation.
    pub fn scaled_yres(&self) -> i32 {
        if self.scaled_yres > 0 {
            self.scaled_yres
        } else {
            self.dpi
        }
    }
    /// Iterator equivalent to Tesseract `ResultIterator` in reading order (bidi).
    pub fn iter(&self) -> iter::ResultIter<'_> {
        iter::ResultIter::new(self)
    }
    /// Iterator equivalent to the strictly left-to-right `LTRResultIterator`.
    pub fn ltr_iter(&self) -> iter::ResultIter<'_> {
        iter::ResultIter::new_ltr(self)
    }
}
