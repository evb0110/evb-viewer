//! Page content streams under OCR replacement. Reads how a page paints its
//! text (rendering mode, graphics state across streams), removes the text an
//! earlier OCR layer or hidden producer text left, keeping every other
//! operator, and draws a structured layer's words as the new layer.

use super::*;
use crate::split_pages::PdfMatrix;
use lopdf::content::{Content, Operation as ContentOperation};

pub(crate) const EVB_OCR_LAYER_BEGIN: &[u8] = b"% EVB_VIEWER_OCR_LAYER_BEGIN\n";
pub(crate) const EVB_OCR_LAYER_END: &[u8] = b"\n% EVB_VIEWER_OCR_LAYER_END\n";
pub(crate) const MAX_OCR_CONTENT_STREAM_BYTES: usize = 64 * 1024 * 1024;

fn is_text_show(operator: &str) -> bool {
    matches!(operator, "Tj" | "TJ" | "'" | "\"")
}

fn unsupported_replacement(detail: &str) -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::InvalidRequest,
        format!("OCR page replacement is unsupported: {detail}"),
    )
}

/// EVB appends its OCR text as a content stream of its own between the marker
/// comments; earlier versions drew a Form XObject inside the same frame. A
/// comment that only names the marker, or a frame merged into other content,
/// is not an EVB layer, so it is never removed as one.
pub(crate) fn is_evb_ocr_layer_stream(bytes: &[u8]) -> bool {
    fn is_marker_comment(line: Option<&[u8]>, marker: &[u8]) -> bool {
        line.and_then(|line| line.strip_prefix(b"%"))
            .is_some_and(|comment| comment.trim_ascii() == marker)
    }
    let is_line_end = |byte: &u8| matches!(byte, b'\n' | b'\r');
    let framed = bytes.trim_ascii();
    is_marker_comment(
        framed.split(is_line_end).next(),
        b"EVB_VIEWER_OCR_LAYER_BEGIN",
    ) && is_marker_comment(
        framed.rsplit(is_line_end).next(),
        b"EVB_VIEWER_OCR_LAYER_END",
    )
}

fn rendering_mode(operation: &ContentOperation) -> Option<i64> {
    operation
        .operands
        .first()
        .and_then(|value| object_to_f64(value).ok())
        .filter(|value| value.fract() == 0.0 && (0.0..=7.0).contains(value))
        .map(|value| value as i64)
}

/// The graphics state `q` saves and `Q` restores that decides what text shows.
#[derive(Clone, Copy)]
pub(crate) struct TextPaintState {
    pub(crate) mode: i64,
    /// The current transformation matrix, `None` once a `cm` could not be read.
    ctm: Option<PdfMatrix>,
    /// No clip or `gs` is in effect, so an image draws as its dictionary says.
    plain: bool,
}

/// One page's text read the way a PDF consumer paints it. The rendering mode
/// is graphics state: `q` saves it and `Q` restores it, across the page's
/// content streams as a consumer concatenates them. The writer removes text
/// through this scan and the OCR eligibility inspection reports through it,
/// so a page the inspection offers for replacement is one the writer accepts.
pub(crate) struct PageTextScan {
    pub(crate) mode: i64,
    ctm: Option<PdfMatrix>,
    plain: bool,
    saved: Vec<TextPaintState>,
    /// Open marked-content sequences, each true when it names optional content.
    marked_optional: Vec<bool>,
    /// How many content streams of the page this scan has read.
    streams: usize,
    /// Painted text shows a later opaque scan may still cover, as (content
    /// stream, operation) indices: a consumer paints the page's streams as one,
    /// so a scan in one stream covers text an earlier stream showed.
    uncovered: Vec<(usize, usize)>,
    /// Whether this page has XObjects that may cover earlier painted text.
    may_cover: bool,
    /// Text painted in a mode no scan covers (4 to 6, which also clip).
    painted_uncoverable: bool,
    /// Whether text the scans read so far leave showing: uncovered text, or
    /// text no scan covers. Settled at the end of each content stream.
    pub(crate) painted: bool,
    pub(crate) hidden: bool,
    /// What the open text object has shown so far. A text object may span
    /// content streams (ISO 32000-1 7.8.2), so this outlives one stream.
    pub(crate) object_hidden: bool,
    pub(crate) object_other: bool,
    /// Why removing this page's hidden text could change what it paints.
    pub(crate) unsupported: Option<&'static str>,
}

impl Default for PageTextScan {
    fn default() -> Self {
        Self {
            mode: 0,
            ctm: Some(PdfMatrix::IDENTITY),
            plain: true,
            saved: Vec::new(),
            marked_optional: Vec::new(),
            streams: 0,
            uncovered: Vec::new(),
            may_cover: false,
            painted_uncoverable: false,
            painted: false,
            hidden: false,
            object_hidden: false,
            object_other: false,
            unsupported: None,
        }
    }
}

impl PageTextScan {
    /// A scan of a page's own content, tracking uncovered text when the page has XObjects.
    pub(crate) fn with_cover(may_cover: bool) -> Self {
        Self {
            may_cover,
            ..Self::default()
        }
    }

    /// Reads the page's next content stream and returns the indices of its
    /// hidden text-show operations: `3 Tr` text, and painted text an opaque
    /// scan later in the stream covers. `on_draw` receives each `Do`'s validated
    /// single-name operand (or `None` when malformed), the rendering mode a Form
    /// XObject drawn there inherits, and the CTM when an opaque cover check is
    /// eligible; returning `true` confirms that draw covers the visible page.
    pub(crate) fn scan_stream(
        &mut self,
        operations: &[ContentOperation],
        mut on_draw: impl FnMut(Option<&[u8]>, i64, Option<PdfMatrix>) -> bool,
    ) -> Vec<usize> {
        let stream = self.streams;
        self.streams += 1;
        let mut hidden = Vec::new();
        for (index, operation) in operations.iter().enumerate() {
            match operation.operator.as_str() {
                "q" => self.saved.push(TextPaintState {
                    mode: self.mode,
                    ctm: self.ctm,
                    plain: self.plain,
                }),
                "Q" => {
                    if let Some(state) = self.saved.pop() {
                        (self.mode, self.ctm, self.plain) = (state.mode, state.ctm, state.plain);
                    }
                }
                "cm" => {
                    self.ctm = self
                        .ctm
                        .zip(PdfMatrix::from_operation(operation).filter(is_finite_pdf_matrix))
                        .map(|(ctm, matrix)| ctm.concat(matrix))
                        .filter(is_finite_pdf_matrix);
                }
                "W" | "W*" | "gs" => self.plain = false,
                "BDC" => self.marked_optional.push(
                    operation
                        .operands
                        .first()
                        .is_some_and(|tag| tag.as_name().is_ok_and(|tag| tag == b"OC")),
                ),
                "BMC" => self.marked_optional.push(false),
                "EMC" => {
                    self.marked_optional.pop();
                }
                "BT" => (self.object_hidden, self.object_other) = (false, false),
                "Tr" => match rendering_mode(operation) {
                    Some(mode) => self.mode = mode,
                    None => self.refuse("a Tr operator is malformed"),
                },
                "Do" => {
                    let name = (operation.operands.len() == 1)
                        .then(|| operation.operands[0].as_name().ok())
                        .flatten();
                    let cover_ctm = (self.may_cover
                        && self.plain
                        && !self.marked_optional.contains(&true)
                        && !self.uncovered.is_empty()
                        && name.is_some())
                    .then_some(self.ctm)
                    .flatten();
                    if on_draw(name, self.mode, cover_ctm)
                        && cover_ctm.is_some()
                        && !self.uncovered.is_empty()
                    {
                        self.hidden = true;
                        let mut earlier = false;
                        for (shown_in, show) in self.uncovered.drain(..) {
                            if shown_in == stream {
                                hidden.push(show);
                            } else {
                                earlier = true;
                            }
                        }
                        if earlier {
                            // The writer rewrites each stream as it reads
                            // it, so an earlier stream's text stays.
                            self.refuse(
                                "an opaque scan covers text an earlier content stream shows",
                            );
                        }
                    }
                }
                operator if is_text_show(operator) => {
                    if self.mode == 3 {
                        hidden.push(index);
                        self.hidden = true;
                        self.object_hidden = true;
                    } else {
                        // Modes 4 to 6 paint and clip; mode 7 only clips. A
                        // page without opaque scans has nothing to cover its text.
                        if self.may_cover && (0..=2).contains(&self.mode) {
                            self.uncovered.push((stream, index));
                        } else {
                            self.painted_uncoverable |= self.mode != 7;
                        }
                        self.object_other = true;
                    }
                    if self.mode >= 4 {
                        self.plain = false;
                        self.refuse("text clipping rendering modes cannot be replaced safely");
                    }
                    if self.object_hidden && self.object_other {
                        // Removing part of a text object moves the text after it.
                        self.refuse("hidden and visible text share one text object");
                    }
                }
                _ => {}
            }
        }
        // Uncovered text stays the page's own unless a later stream's scan covers it.
        self.painted = self.painted_uncoverable || !self.uncovered.is_empty();
        hidden.sort_unstable();
        if !hidden.is_empty()
            && operations
                .iter()
                .any(|operation| operation.operator == "BI")
        {
            self.refuse("hidden text shares a content stream with an inline image");
        }
        hidden
    }

    pub(crate) fn refuse(&mut self, reason: &'static str) {
        self.unsupported.get_or_insert(reason);
    }
}

pub(crate) fn read_content_stream(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    object_id: ObjectId,
) -> Result<Option<Vec<u8>>> {
    if !incremental.new_document.has_object(object_id) {
        return incremental.read_base_stream_bounded(
            structural,
            object_id,
            MAX_OCR_CONTENT_STREAM_BYTES,
        );
    }
    let document = &incremental.new_document;
    let Ok(Object::Stream(stream)) = document.get_object(object_id) else {
        return Ok(None);
    };
    Ok(crate::plain_stream_with_limit(stream, MAX_OCR_CONTENT_STREAM_BYTES).ok())
}

/// The graphics state a removed show operator leaves for later text. `"` sets
/// word and character spacing (`aw ac "` is `aw Tw ac Tc` then a show), and
/// the spacing persists past the show and its text object. Other show
/// operators only move the text position, which the next text object resets.
fn state_left_by_show(operation: ContentOperation) -> Vec<ContentOperation> {
    if operation.operator != "\"" {
        return Vec::new();
    }
    match <[Object; 3]>::try_from(operation.operands) {
        Ok([word_spacing, character_spacing, _]) => vec![
            ContentOperation::new("Tw", vec![word_spacing]),
            ContentOperation::new("Tc", vec![character_spacing]),
        ],
        Err(_) => Vec::new(),
    }
}

/// The font resources a content stream selects with `Tf`.
fn selected_fonts(operations: &[ContentOperation]) -> impl Iterator<Item = &[u8]> {
    operations.iter().filter_map(|operation| {
        (operation.operator == "Tf")
            .then(|| operation.operands.first()?.as_name().ok())
            .flatten()
    })
}

/// What removing a page's earlier OCR text left behind: the fonts the removed
/// EVB layers selected, and those the page's remaining streams select, when
/// every remaining stream could be read.
#[derive(Default)]
pub(crate) struct StrippedOcrText {
    pub(crate) removed_layer_fonts: HashSet<Vec<u8>>,
    pub(crate) kept_fonts: Option<HashSet<Vec<u8>>>,
}

/// Remove previous OCR text from a page whose dictionary is already in the
/// incremental revision. EVB layers go by their marker. Hidden text from
/// other producers goes by rendering mode; a stream that holds it is rewritten
/// without those show operators and otherwise unchanged.
pub(crate) fn strip_previous_ocr_text(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_id: ObjectId,
) -> Result<StrippedOcrText> {
    let content_ids = incremental.new_document.get_page_contents(page_id);
    let mut kept = Vec::with_capacity(content_ids.len());
    let mut changed = false;
    let mut stripped = StrippedOcrText {
        kept_fonts: Some(HashSet::new()),
        ..StrippedOcrText::default()
    };
    // The page's images and boxes are those the inspection read.
    let cover = PageCover::read(&incremental.previous_document, page_id);
    let mut scan = PageTextScan::with_cover(cover.is_some());
    for content_id in content_ids {
        let Some(bytes) = read_content_stream(incremental, structural, content_id)? else {
            stripped.kept_fonts = None;
            kept.push(content_id);
            continue;
        };
        if is_evb_ocr_layer_stream(&bytes) {
            if let Ok(Ok(content)) = parse_content(&bytes) {
                stripped
                    .removed_layer_fonts
                    .extend(selected_fonts(&content.operations).map(<[u8]>::to_vec));
            }
            changed = true;
            continue;
        }
        let Ok(content) = parse_content(&bytes)? else {
            stripped.kept_fonts = None;
            kept.push(content_id);
            continue;
        };
        if let Some(fonts) = stripped.kept_fonts.as_mut() {
            fonts.extend(selected_fonts(&content.operations).map(<[u8]>::to_vec));
        }
        let hidden = scan.scan_stream(&content.operations, |name, _, ctm| {
            match (name, ctm, cover.as_ref()) {
                (Some(name), Some(ctm), Some(cover)) => {
                    cover.covers(incremental, structural, name, ctm)
                }
                _ => false,
            }
        });
        if let Some(reason) = scan.unsupported {
            return Err(unsupported_replacement(reason));
        }
        if hidden.is_empty() {
            kept.push(content_id);
            continue;
        }
        changed = true;
        // Only the show operators go. The stream's graphics state (cm, clip,
        // Tr, colour, width) may scale or clip a later stream's painting, so
        // the rest of the stream stays even when it paints nothing itself.
        let remaining = content
            .operations
            .into_iter()
            .enumerate()
            .flat_map(|(index, operation)| {
                if hidden.binary_search(&index).is_ok() {
                    state_left_by_show(operation)
                } else {
                    vec![operation]
                }
            })
            .collect::<Vec<_>>();
        let mut stream = Stream::new(
            Dictionary::new(),
            Content {
                operations: remaining,
            }
            .encode()?,
        );
        stream.compress()?;
        kept.push(incremental.new_document.add_object(stream));
    }
    if changed {
        incremental.new_document.get_dictionary_mut(page_id)?.set(
            "Contents",
            Object::Array(kept.into_iter().map(Object::Reference).collect()),
        );
    }
    Ok(stripped)
}

/// The direction in the layer's text space of a line turned `degrees`
/// counterclockwise in the raster, whose pixels the layer scales by `scale`;
/// exact at quarter turns.
fn line_axes(degrees: f64, scale: (f64, f64)) -> (f64, f64) {
    let quarter = degrees / 90.0;
    let (cos, sin) = if quarter.fract() == 0.0 {
        match quarter.rem_euclid(4.0) as i64 {
            0 => (1.0, 0.0),
            1 => (0.0, 1.0),
            2 => (-1.0, 0.0),
            _ => (0.0, -1.0),
        }
    } else {
        let (sin, cos) = degrees.to_radians().sin_cos();
        (cos, sin)
    };
    let (x, y) = (cos * scale.0, sin * scale.1);
    let length = x.hypot(y);
    (x / length, y / length)
}

/// The share of a box's extent a fitted word keeps at least, when a turned
/// box is too short to hold the word's run and height.
const MIN_FIT_SHARE: f64 = 0.25;

/// A word fitted to its box: where its glyph box starts (the descent line's
/// start), the run's direction and up axes, its length and its height.
pub(crate) struct WordFrame {
    pub(crate) start: (f64, f64),
    pub(crate) along: (f64, f64),
    pub(crate) up: (f64, f64),
    pub(crate) length: f64,
    pub(crate) height: f64,
}

/// Fits a word's run to its ink box in text space (the displayed page's
/// points, y up), given in points from the top. An upright line keeps the box
/// exactly: the run spans its width and the glyph box its height. A line its
/// text angle turns by `axes` fits the turned rectangle whose bounding box is
/// the word's box, so the run follows the line. When no such rectangle keeps a
/// quarter of the box's extent each way, the rectangle that keeps it shrinks
/// about the box's centre until its bounding box fits the word's box.
fn fit_word(bbox: [f64; 4], page_height: f64, axes: (f64, f64)) -> WordFrame {
    let [left, top, right, bottom] = bbox;
    let (width, height) = (right - left, bottom - top);
    let low = (left, page_height - bottom);
    let (cos, sin) = axes;
    let along = (cos, sin);
    let up = (-sin, cos);
    let (major, minor, extent_along, extent_across) = if cos.abs() >= sin.abs() {
        (cos.abs(), sin.abs(), width, height)
    } else {
        (sin.abs(), cos.abs(), height, width)
    };
    let determinant = major * major - minor * minor;
    let run_height = if determinant > 1e-6 {
        (major * extent_across - minor * extent_along) / determinant
    } else {
        0.0
    }
    .max(extent_across * MIN_FIT_SHARE);
    let length = ((extent_along - minor * run_height) / major).max(extent_along * MIN_FIT_SHARE);
    let envelope = |length: f64, run_height: f64| {
        (
            length * cos.abs() + run_height * sin.abs(),
            length * sin.abs() + run_height * cos.abs(),
        )
    };
    let (envelope_width, envelope_height) = envelope(length, run_height);
    let shrink = (width / envelope_width)
        .min(height / envelope_height)
        .min(1.0);
    let (length, run_height) = (length * shrink, run_height * shrink);
    let (envelope_width, envelope_height) = envelope(length, run_height);
    let corners = [
        (0.0, 0.0),
        (length * along.0, length * along.1),
        (run_height * up.0, run_height * up.1),
        (
            length * along.0 + run_height * up.0,
            length * along.1 + run_height * up.1,
        ),
    ];
    let min_x = corners
        .iter()
        .map(|corner| corner.0)
        .fold(f64::INFINITY, f64::min);
    let min_y = corners
        .iter()
        .map(|corner| corner.1)
        .fold(f64::INFINITY, f64::min);
    WordFrame {
        start: (
            low.0 - min_x + (width - envelope_width).max(0.0) / 2.0,
            low.1 - min_y + (height - envelope_height).max(0.0) / 2.0,
        ),
        along,
        up,
        length,
        height: run_height,
    }
}

/// The layer's content: in text space (the displayed page's points, raster
/// pixels scaled by `scale`) mapped by `matrix`, one invisible text object per
/// block, `T*` before each later line, and each word drawn over its box.
fn layer_content(
    layer: &OcrStructuredPageLayer,
    matrix: [f64; 6],
    scale: (f64, f64),
    fonts: &OcrPageFonts,
) -> Result<LayerContent> {
    let (sx, sy) = scale;
    let mut content = LayerContent::default();
    content.push(ContentOperation::new("q", Vec::new()))?;
    content.push(placement_cm(matrix)?)?;
    for block in &layer.blocks {
        content.push(ContentOperation::new("BT", Vec::new()))?;
        content.push(ContentOperation::new("Tr", vec![3.into()]))?;
        for (index, line) in block.lines.iter().enumerate() {
            if index > 0 {
                content.push(ContentOperation::new("T*", Vec::new()))?;
            }
            // A line keeps the upright page's axes unless it is turned: a
            // baseline's slope is Tesseract's fit to its ink, and words turned
            // by it read worse in PDF.js, Poppler and PDFKit than words that
            // fill their upright boxes, as earlier layers drew them.
            let axes = line_axes(line.text_angle.unwrap_or(0.0), scale);
            let page_height = layer.raster_height_px * sy;
            for word in &line.words {
                let [left, top, right, bottom] = word.bbox;
                let frame = fit_word(
                    [left * sx, top * sy, right * sx, bottom * sy],
                    page_height,
                    axes,
                );
                word_operations(word, &frame, fonts, &mut content)?;
            }
        }
        content.push(ContentOperation::new("ET", Vec::new()))?;
    }
    content.push(ContentOperation::new("Q", Vec::new()))?;
    Ok(content)
}

/// Replaces a page's OCR text with `layer`, which holds words. The new layer
/// becomes the page's first content stream. The layer's coordinates assume
/// the default graphics state, and the page may leave a cm, clip or text state
/// open, so a layer appended after the page's content would be drawn through
/// it. Placed first, the layer starts in the default state; the page's own
/// streams keep their painting.
pub(crate) fn replace_page_ocr_text(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_id: ObjectId,
    matrix: [f64; 6],
    scale: (f64, f64),
    layer: &OcrStructuredPageLayer,
    font_cache: &mut OcrFontCache,
) -> Result<bool> {
    let stripped = strip_previous_ocr_text(incremental, structural, page_id)?;
    let fonts = name_ocr_fonts(
        incremental,
        structural,
        page_id,
        &stripped,
        layer,
        font_cache,
    )?;
    let content = layer_content(layer, matrix, scale, &fonts)?;
    let mut stream = Stream::new(
        Dictionary::new(),
        [
            EVB_OCR_LAYER_BEGIN,
            content.bytes.as_slice(),
            EVB_OCR_LAYER_END,
        ]
        .concat(),
    );
    stream.compress()?;
    let layer_id = incremental.new_document.add_object(stream);
    let mut contents = incremental.new_document.get_page_contents(page_id);
    contents.insert(0, layer_id);
    incremental.new_document.get_dictionary_mut(page_id)?.set(
        "Contents",
        Object::Array(contents.into_iter().map(Object::Reference).collect()),
    );
    Ok(content.uses_actual_text)
}

/// Form XObjects nest; deeper drawing is unusual and is reported as uncertain.
pub(crate) const MAX_OCR_VISIBILITY_FORM_DEPTH: usize = 16;
/// Decoded Form XObject content one page inspection reads before it stops
/// and reports the rest of the page as uncertain.
const MAX_OCR_VISIBILITY_FORM_BYTES: usize = MAX_OCR_CONTENT_STREAM_BYTES;
/// Maximum Form visits per page under active-path recursion to bound DAG fanout.
const MAX_OCR_VISIBILITY_FORM_VISITS: usize = 512;

/// What one page shows beyond the scan of its own content: text in the Form
/// XObjects it draws, and content that could not be read. The writer leaves
/// forms alone, so their text decides whether the page paints text, and
/// hidden text in a form is text a replacement would keep beside the new layer.
pub(crate) struct PageTextInspection<'a> {
    pub(crate) structural: Option<StructuralSource<'a>>,
    active_path: Vec<ObjectId>,
    inspected_forms: usize,
    decoded_bytes: usize,
    pub(crate) painted: bool,
    pub(crate) uncertain: Option<&'static str>,
}

impl<'a> PageTextInspection<'a> {
    pub(crate) fn new(structural: Option<StructuralSource<'a>>) -> Self {
        Self {
            structural,
            active_path: Vec::new(),
            inspected_forms: 0,
            decoded_bytes: 0,
            painted: false,
            uncertain: None,
        }
    }

    pub(crate) fn doubt(&mut self, reason: &'static str) {
        self.uncertain.get_or_insert(reason);
    }

    pub(crate) fn inspect(
        &mut self,
        source: &FormInspectionSource<'_>,
        resources: &Dictionary,
        name: &[u8],
        mode: i64,
        depth: usize,
    ) -> Result<()> {
        let document = source.document();
        let Some(entry) = resources
            .get(b"XObject")
            .ok()
            .and_then(|xobjects| document.resolved(xobjects).ok())
            .and_then(|xobjects| xobjects.as_dict().ok())
            .and_then(|xobjects| xobjects.get(name).ok())
        else {
            self.doubt("a drawn XObject could not be resolved");
            return Ok(());
        };
        let Some((form_id, Object::Stream(stream))) = resolve_object_with_id(document, entry)
        else {
            self.doubt("a drawn XObject could not be read");
            return Ok(());
        };
        let subtype = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|obj| document.resolved(obj).ok())
            .and_then(|obj| obj.as_name().ok());
        match subtype {
            Some(b"Form") => {}
            Some(b"Image") => return Ok(()),
            _ => {
                self.doubt("a drawn XObject has an unknown subtype");
                return Ok(());
            }
        }
        if form_id.is_some_and(|id| self.active_path.contains(&id)) {
            self.doubt("Form XObjects contain a reference cycle");
            return Ok(());
        }
        if depth >= MAX_OCR_VISIBILITY_FORM_DEPTH {
            self.doubt("Form XObjects are nested too deeply to inspect");
            return Ok(());
        }
        if self.inspected_forms >= MAX_OCR_VISIBILITY_FORM_VISITS {
            self.doubt("the page's Form XObjects exceed the inspection budget");
            return Ok(());
        }
        self.inspected_forms += 1;
        // A form without its own resources uses those of the content drawing it.
        let form_resources = match stream.dict.get(b"Resources") {
            Ok(object) => match document.resolved(object).ok() {
                Some(Object::Dictionary(dict)) => dict,
                Some(Object::Null) => resources,
                _ => {
                    self.doubt("a Form XObject's resources could not be read");
                    return Ok(());
                }
            },
            Err(_) => resources,
        }
        .clone();
        let Some(bytes) = source.read(self.structural, form_id, stream)? else {
            self.doubt("a Form XObject's content could not be read");
            return Ok(());
        };
        self.decoded_bytes = self.decoded_bytes.saturating_add(bytes.len());
        if self.decoded_bytes > MAX_OCR_VISIBILITY_FORM_BYTES {
            self.doubt("the page's Form XObjects exceed the inspection budget");
            return Ok(());
        }
        let Ok(Ok(content)) = parse_content(&bytes) else {
            self.doubt("a Form XObject's content could not be parsed");
            return Ok(());
        };
        // A form starts from the graphics state at its `Do` and cannot change
        // the state of the content that draws it.
        let mut scan = PageTextScan {
            mode,
            ..PageTextScan::default()
        };
        let mut draws = Vec::new();
        scan.scan_stream(&content.operations, |draw_name, draw_mode, _| {
            match draw_name {
                Some(draw_name) => draws.push((draw_name.to_vec(), draw_mode)),
                None => self.doubt("a Form XObject has a malformed draw"),
            }
            false
        });
        self.painted |= scan.painted;
        if scan.unsupported.is_some() && !scan.painted {
            self.doubt("text inside a Form XObject cannot be preserved");
        }
        if scan.hidden {
            self.doubt("hidden text inside a Form XObject is not removed by OCR replacement");
        }
        if let Some(id) = form_id {
            self.active_path.push(id);
        }
        let result = draws.into_iter().try_for_each(|(child, child_mode)| {
            self.inspect(source, &form_resources, &child, child_mode, depth + 1)
        });
        if form_id.is_some() {
            self.active_path.pop();
        }
        result
    }
}

pub(crate) enum FormInspectionSource<'a> {
    Incremental(&'a IncrementalDocument),
    Document(&'a Document),
}

impl FormInspectionSource<'_> {
    fn document(&self) -> &Document {
        match self {
            Self::Incremental(doc) => &doc.previous_document,
            Self::Document(doc) => doc,
        }
    }

    fn read(
        &self,
        structural: Option<StructuralSource<'_>>,
        id: Option<ObjectId>,
        stream: &Stream,
    ) -> Result<Option<Vec<u8>>> {
        match (self, id) {
            (Self::Incremental(doc), Some(id)) => read_content_stream(doc, structural, id),
            _ => Ok(crate::plain_stream_with_limit(stream, MAX_OCR_CONTENT_STREAM_BYTES).ok()),
        }
    }
}

pub(crate) fn form_text_omission(source: &Document, page_id: ObjectId) -> Result<()> {
    let bytes = crate::page_content_with_limit(source, page_id, MAX_OCR_CONTENT_STREAM_BYTES)?;
    let content = parse_content(&bytes)??;
    let resources = page_resources(source, page_id)?;
    let mut scan = PageTextScan::default();
    let mut draws = Vec::new();
    let mut malformed = false;
    scan.scan_stream(&content.operations, |name, mode, _| {
        match name {
            Some(name) => draws.push((name.to_vec(), mode)),
            None => malformed = true,
        }
        false
    });
    if malformed {
        return Err("overlay-text cannot inspect a malformed XObject draw".into());
    }
    let mut inspection = PageTextInspection::new(None);
    let source = FormInspectionSource::Document(source);
    for (name, mode) in draws {
        inspection.inspect(&source, &resources, &name, mode, 0)?;
    }
    if inspection.painted || inspection.uncertain.is_some() {
        return Err(format!(
            "overlay-text cannot preserve Form XObject text: {}",
            inspection
                .uncertain
                .unwrap_or("text is drawn inside a Form XObject")
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_on_a_page_without_scans_is_painted_without_waiting_for_a_cover() {
        let mut scan = PageTextScan::default();
        let first = Content::decode(b"BT (a) Tj (b) Tj ET").unwrap();
        let second = Content::decode(b"/Im0 Do BT 2 Tr (c) Tj ET").unwrap();
        assert!(scan
            .scan_stream(&first.operations, |_, _, _| false)
            .is_empty());
        assert!(scan
            .scan_stream(&second.operations, |_, _, _| false)
            .is_empty());
        assert!(scan.painted && !scan.hidden && scan.unsupported.is_none());
        // No later scan can cover the text, so none of it waits for one.
        assert!(scan.uncovered.is_empty());
    }
}
