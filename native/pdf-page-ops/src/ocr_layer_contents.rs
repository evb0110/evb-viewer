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
    /// Intersection of single-rectangle `re W`/`W*` clips active in this state.
    clip: Option<PdfRect>,
}

#[derive(Clone, Copy)]
enum PendingClipRect {
    Empty,
    Rect(PdfRect),
    Other,
}

fn intersect_clip_rect(left: PdfRect, right: PdfRect) -> PdfRect {
    PdfRect {
        x1: left.x1.max(right.x1),
        y1: left.y1.max(right.y1),
        x2: left.x2.min(right.x2),
        y2: left.y2.min(right.y2),
    }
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
    clip: Option<PdfRect>,
    pending_rect: PendingClipRect,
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
            clip: None,
            pending_rect: PendingClipRect::Empty,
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
    /// XObject drawn there inherits, the current CTM, any active single-rect
    /// clip, and whether an opaque cover check is eligible; returning `true`
    /// confirms that draw covers the visible page.
    pub(crate) fn scan_stream(
        &mut self,
        operations: &[ContentOperation],
        mut on_draw: impl FnMut(Option<&[u8]>, i64, Option<PdfMatrix>, Option<PdfRect>, bool) -> bool,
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
                    clip: self.clip,
                }),
                "Q" => {
                    if let Some(state) = self.saved.pop() {
                        (self.mode, self.ctm, self.plain, self.clip) =
                            (state.mode, state.ctm, state.plain, state.clip);
                    }
                }
                "cm" => {
                    self.ctm = self
                        .ctm
                        .zip(PdfMatrix::from_operation(operation).filter(is_finite_pdf_matrix))
                        .map(|(ctm, matrix)| ctm.concat(matrix))
                        .filter(is_finite_pdf_matrix);
                }
                "re" => {
                    self.pending_rect = match (self.pending_rect, self.ctm) {
                        (PendingClipRect::Empty, Some(ctm)) if operation.operands.len() == 4 => {
                            let nums: Option<[f64; 4]> = (0..4)
                                .map(|i| {
                                    object_to_f64(&operation.operands[i])
                                        .ok()
                                        .filter(|v| v.is_finite())
                                })
                                .collect::<Option<Vec<_>>>()
                                .and_then(|v| v.try_into().ok());
                            nums.and_then(|[x, y, w, h]| {
                                crate::ocr_layer::visibility::transform_rect_bbox(
                                    ctm,
                                    PdfRect {
                                        x1: x.min(x + w),
                                        y1: y.min(y + h),
                                        x2: x.max(x + w),
                                        y2: y.max(y + h),
                                    },
                                )
                            })
                            .map_or(PendingClipRect::Other, PendingClipRect::Rect)
                        }
                        _ => PendingClipRect::Other,
                    };
                }
                "m" | "l" | "c" | "v" | "y" | "h" => self.pending_rect = PendingClipRect::Other,
                "n" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                    self.pending_rect = PendingClipRect::Empty;
                }
                "W" | "W*" => {
                    self.plain = false;
                    if let PendingClipRect::Rect(rect) = self.pending_rect {
                        self.clip = Some(match self.clip {
                            Some(current) => intersect_clip_rect(current, rect),
                            None => rect,
                        });
                    }
                }
                "gs" => self.plain = false,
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
                    let can_cover = self.may_cover
                        && self.plain
                        && !self.marked_optional.contains(&true)
                        && !self.uncovered.is_empty()
                        && name.is_some()
                        && self.ctm.is_some();
                    if on_draw(name, self.mode, self.ctm, self.clip, can_cover)
                        && can_cover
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
        let hidden = scan.scan_stream(&content.operations, |name, _, ctm, _, can_cover| {
            match (can_cover, name, ctm, cover.as_ref()) {
                (true, Some(name), Some(ctm), Some(cover)) => {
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

use crate::ocr_layer::layout;

/// The layer's content: in text space (the displayed page's points, raster
/// pixels scaled by `scale`) mapped by `matrix`, one invisible text object per
/// block, `T*` before each later line, and each word drawn over its box.
pub(crate) fn layer_content(
    layer: &OcrStructuredPageLayer,
    matrix: [f64; 6],
    scale: (f64, f64),
    fonts: &OcrPageFonts,
) -> Result<LayerContent> {
    let mut content = LayerContent::default();
    content.push(ContentOperation::new("q", Vec::new()))?;
    content.push(placement_cm(matrix)?)?;
    let mut prev_bottom_edge = None;
    for (block_index, block) in layer.blocks.iter().enumerate() {
        let has_block_mark = block.role.is_some();
        if let Some(role) = block.role {
            let mut props = Dictionary::new();
            props.set("Role", Object::Name(role.pdf_name().to_vec()));
            if let Some(level) = block.heading_level {
                props.set("Level", Object::Integer(i64::from(level)));
            }
            if let Some(cell) = block.table_cell {
                props.set("TableId", Object::Integer(i64::from(cell.table_id)));
                props.set("Row", Object::Integer(i64::from(cell.row)));
                props.set("Col", Object::Integer(i64::from(cell.col)));
                if let Some(row_span) = cell.row_span {
                    props.set("RowSpan", Object::Integer(i64::from(row_span)));
                }
                if let Some(col_span) = cell.col_span {
                    props.set("ColSpan", Object::Integer(i64::from(col_span)));
                }
            }
            content.push(ContentOperation::new(
                "BDC",
                vec![
                    Object::Name(crate::ocr_layer::OCR_BLOCK_MARKED_TAG.to_vec()),
                    Object::Dictionary(props),
                ],
            ))?;
        }
        content.push(ContentOperation::new("BT", Vec::new()))?;
        content.push(ContentOperation::new("Tr", vec![3.into()]))?;
        for (index, line) in block.lines.iter().enumerate() {
            if index > 0 {
                content.push(ContentOperation::new("T*", Vec::new()))?;
            }
            if line.paragraph_break == Some(true) {
                content.push(ContentOperation::new(
                    "MP",
                    vec![Object::Name(
                        crate::ocr_layer::OCR_PARAGRAPH_BREAK_TAG.to_vec(),
                    )],
                ))?;
            }
            let next_line = block.lines.get(index + 1).or_else(|| {
                layer
                    .blocks
                    .get(block_index + 1)
                    .and_then(|next_block| next_block.lines.first())
            });
            let (frames, next_prev_edge) = layout::layout_line_word_frames(
                line,
                layer.raster_height_px,
                scale,
                prev_bottom_edge,
                next_line,
            );
            prev_bottom_edge = next_prev_edge;
            for (word, frame) in line.words.iter().zip(&frames) {
                layout::word_operations(word, frame, fonts, &mut content)?;
            }
        }
        content.push(ContentOperation::new("ET", Vec::new()))?;
        if has_block_mark {
            content.push(ContentOperation::new("EMC", Vec::new()))?;
        }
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

pub(crate) use crate::ocr_layer::visibility::form_text_omission;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_on_a_page_without_scans_is_painted_without_waiting_for_a_cover() {
        let mut scan = PageTextScan::default();
        let first = Content::decode(b"BT (a) Tj (b) Tj ET").unwrap();
        let second = Content::decode(b"/Im0 Do BT 2 Tr (c) Tj ET").unwrap();
        assert!(scan
            .scan_stream(&first.operations, |_, _, _, _, _| false)
            .is_empty());
        assert!(scan
            .scan_stream(&second.operations, |_, _, _, _, _| false)
            .is_empty());
        assert!(scan.painted && !scan.hidden && scan.unsupported.is_none());
        // No later scan can cover the text, so none of it waits for one.
        assert!(scan.uncovered.is_empty());
    }

    #[test]
    fn scan_stream_validates_tr_operands_earlier_stream_cover_inline_images_and_quote_state() {
        // Fractional and out-of-range Tr values are refused as malformed and never become mode 3.
        for stream_bytes in [
            b"BT /F1 12 Tf 3.5 Tr (old) Tj ET".as_slice(),
            b"BT /F1 12 Tf 8 Tr (old) Tj ET".as_slice(),
        ] {
            let mut scan = PageTextScan::default();
            let content = Content::decode(stream_bytes).unwrap();
            let hidden = scan.scan_stream(&content.operations, |_, _, _, _, _| false);
            assert!(hidden.is_empty());
            assert!(scan.painted && !scan.hidden);
            assert_eq!(scan.unsupported, Some("a Tr operator is malformed"));
        }

        // Malformed 3-operand `re` does not panic and leaves clip unset.
        let mut bad_re = PageTextScan::default();
        let bad_re_ops = Content::decode(b"0 0 100 re W n").unwrap();
        assert!(bad_re
            .scan_stream(&bad_re_ops.operations, |_, _, _, _, _| false)
            .is_empty());
        assert!(bad_re.clip.is_none());

        // An opaque cover in a later content stream refuses replacement of text from an earlier stream.
        let mut multi = PageTextScan::with_cover(true);
        let s0 = Content::decode(b"BT /F1 12 Tf (old) Tj ET").unwrap();
        let s1 = Content::decode(b"/Im0 Do").unwrap();
        assert!(multi
            .scan_stream(&s0.operations, |_, _, _, _, _| false)
            .is_empty());
        assert!(multi
            .scan_stream(&s1.operations, |_, _, _, _, _| true)
            .is_empty());
        assert_eq!(
            multi.unsupported,
            Some("an opaque scan covers text an earlier content stream shows")
        );

        // An inline image with no hidden text must not trigger the inline-image refusal.
        let mut bi_scan = PageTextScan::default();
        let bi_ops = vec![
            ContentOperation::new("BI", Vec::new()),
            ContentOperation::new("EI", Vec::new()),
        ];
        assert!(bi_scan
            .scan_stream(&bi_ops, |_, _, _, _, _| false)
            .is_empty());
        assert_eq!(bi_scan.unsupported, None);

        // Removing a hidden `"` operator preserves Tw and Tc; removing `Tj` leaves no spacing ops.
        let quote_left = state_left_by_show(ContentOperation::new(
            "\"",
            vec![1.into(), 2.into(), Object::string_literal("old")],
        ));
        assert_eq!(quote_left.len(), 2);
        assert_eq!(quote_left[0].operator, "Tw");
        assert_eq!(quote_left[1].operator, "Tc");
        assert!(state_left_by_show(ContentOperation::new(
            "Tj",
            vec![Object::string_literal("old")],
        ))
        .is_empty());
    }
}
