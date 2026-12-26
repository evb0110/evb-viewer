//! Page content streams under OCR replacement. Reads how a page paints its
//! text (rendering mode, graphics state across streams), removes the text an
//! earlier OCR layer or hidden producer text left, keeping every other
//! operator, and draws a structured layer's words as the new layer.

use super::*;
use crate::split_pages::PdfMatrix;
use lopdf::content::{Content, Operation as ContentOperation};
use serde::Serialize;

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

const END_OF_CONTENT: &str = "EvbEndOfContent";
/// Conservative threshold below `lopdf::reader::MAX_NESTING_DEPTH` (100) so
/// deeply nested `[` / `<<` constructs fall back to buffered parsing before
/// mutating live page scan state.
const NESTING_FALLBACK_DEPTH: usize = 64;

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Returns `true` when `bytes` must use buffered `parse_content_with_completeness`
/// rather than `Content::decode_iter`:
/// - `b"BI"` may trigger `inline_image`'s hard failure or preflight bounds;
/// - `END_OF_CONTENT` could collide with the appended completeness sentinel;
/// - deeply nested `[` / `<<` delimiters (`>= 64`) could trigger `lopdf`'s
///   `MAX_NESTING_DEPTH` (100) hard failure mid-stream.
fn stream_needs_buffered_parse(bytes: &[u8]) -> bool {
    if contains_bytes(bytes, b"BI") || contains_bytes(bytes, END_OF_CONTENT.as_bytes()) {
        return true;
    }
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                i += 1;
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'(' => {
                i += 1;
                let mut parens = 1usize;
                while i < bytes.len() && parens > 0 {
                    match bytes[i] {
                        b'\\' => i = i.saturating_add(2),
                        b'(' => {
                            parens += 1;
                            i += 1;
                        }
                        b')' => {
                            parens -= 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'[' => {
                depth += 1;
                if depth >= NESTING_FALLBACK_DEPTH {
                    return true;
                }
                i += 1;
            }
            b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'<' if bytes.get(i + 1) == Some(&b'<') => {
                depth += 1;
                if depth >= NESTING_FALLBACK_DEPTH {
                    return true;
                }
                i += 2;
            }
            b'<' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'>' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'>' if bytes.get(i + 1) == Some(&b'>') => {
                depth = depth.saturating_sub(1);
                i += 2;
            }
            _ => i += 1,
        }
    }
    false
}

/// Streams a PDF content stream's operations without allocating a `Vec<Operation>`.
///
/// Mirrors `parse_content_with_completeness`: returns `Err(_)` on inline-image
/// preflight refusal, `Ok(None)` on a lopdf decode error, or `Ok(Some(complete))`
/// when decoded. Any stream that can fail with a hard `lopdf` decode error is
/// routed through `parse_content_with_completeness` before invoking `on_op`, so
/// returning `Ok(None)` never leaves caller state partially mutated. Stopping
/// early by returning `false` from `on_op` terminates iteration immediately.
pub(crate) fn stream_content_operations(
    bytes: &mut Vec<u8>,
    mut on_op: impl FnMut(&ContentOperation) -> bool,
) -> Result<Option<bool>> {
    if stream_needs_buffered_parse(bytes) {
        let Ok((content, complete)) = parse_content_with_completeness(bytes)? else {
            return Ok(None);
        };
        for operation in &content.operations {
            if !on_op(operation) {
                break;
            }
        }
        return Ok(Some(complete));
    }
    // SAFETY(bounds): `bytes` has no `BI` sequence, so `walk_inline_images`
    // is a no-op; appending a space + sentinel operator detects whether
    // `decode_iter` consumed the entire stream (a space never closes an
    // unterminated `%` comment, matching `Content::decode_strict`) without
    // materializing every operation.
    let original_len = bytes.len();
    bytes.reserve_exact(END_OF_CONTENT.len() + 1);
    bytes.push(b' ');
    bytes.extend_from_slice(END_OF_CONTENT.as_bytes());
    let mut saw_complete_sentinel = false;
    let mut parse_failed = false;
    let mut emitted_any = false;
    {
        let mut iter = Content::decode_iter(bytes);
        while let Some(step) = iter.next() {
            match step {
                Ok(operation) if operation.operator == END_OF_CONTENT => {
                    saw_complete_sentinel = operation.operands.is_empty() && iter.next().is_none();
                    break;
                }
                Ok(operation) => {
                    emitted_any = true;
                    if !on_op(&operation) {
                        break;
                    }
                }
                Err(_) => {
                    parse_failed = true;
                    break;
                }
            }
        }
    }
    bytes.truncate(original_len);
    if parse_failed {
        debug_assert!(
            !emitted_any,
            "stream_needs_buffered_parse must pre-route every fallible stream"
        );
        return Ok(None);
    }
    Ok(Some(saw_complete_sentinel))
}

/// The graphics state `q` saves and `Q` restores that decides what text shows.
pub(crate) struct TextPaintState {
    pub(crate) mode: i64,
    /// The current transformation matrix, `None` once a `cm` could not be read.
    ctm: Option<PdfMatrix>,
    /// No clip or `gs` is in effect, so an image draws as its dictionary says.
    plain: bool,
    clip: Clip,
}

#[path = "ocr_layer_clip.rs"]
mod clip;
pub(crate) use clip::Clip;
use clip::ClipPath;

/// One page's text read the way a PDF consumer paints it. The rendering mode
/// is graphics state: `q` saves it and `Q` restores it, across the page's
/// content streams as a consumer concatenates them. The writer removes text
/// through this scan and the OCR eligibility inspection reports through it,
/// so a page the inspection offers for replacement is one the writer accepts.
pub(crate) struct PageTextScan {
    pub(crate) mode: i64,
    ctm: Option<PdfMatrix>,
    plain: bool,
    pub(crate) clip: Clip,
    path: ClipPath,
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
            clip: Clip::default(),
            path: ClipPath::default(),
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

    /// Keep Form paths in page space, including the clip inherited at Do.
    pub(crate) fn in_form(
        mode: i64,
        ctm: Option<PdfMatrix>,
        parent: Clip,
        bounds: Option<[f64; 4]>,
    ) -> Self {
        let clip = match (ctm, bounds) {
            (Some(matrix), Some(rect)) => ClipPath::form_box(matrix, rect, &parent),
            _ => parent,
        };
        Self {
            mode,
            ctm,
            clip,
            ..Self::default()
        }
    }

    /// Reads the page's next content stream and returns the indices of its
    /// hidden text-show operations: `3 Tr` text, and painted text an opaque
    /// scan later in the stream covers. `on_draw` receives each `Do`'s validated
    /// single-name operand (or `None` when malformed), the rendering mode a Form
    /// XObject drawn there inherits, the current CTM, the confirmed clip
    /// interior, and whether an opaque cover check is eligible; returning `true`
    /// confirms that draw covers the visible page.
    #[cfg(test)]
    pub(crate) fn scan_stream(
        &mut self,
        operations: &[ContentOperation],
        mut on_draw: impl FnMut(Option<&[u8]>, i64, Option<PdfMatrix>, Clip, bool) -> bool,
    ) -> Vec<usize> {
        let mut hidden = Vec::new();
        let _ = self.scan_with_ops(&mut hidden, &mut on_draw, |visit| {
            for operation in operations {
                visit(operation);
            }
            Ok(Some(true))
        });
        hidden
    }

    /// Streams and scans a page content stream directly from `bytes` without
    /// buffering all decoded operations or copying page scan state. Fallible
    /// streams are pre-routed through `parse_content_with_completeness` before
    /// advancing `self`, so `Ok(None)` leaves `self` untouched.
    pub(crate) fn scan_bytes(
        &mut self,
        bytes: &mut Vec<u8>,
        mut on_op: impl FnMut(&ContentOperation),
        mut on_draw: impl FnMut(Option<&[u8]>, i64, Option<PdfMatrix>, Clip, bool) -> bool,
    ) -> Result<Option<(Vec<usize>, bool)>> {
        let mut hidden = Vec::new();
        let parsed = self.scan_with_ops(&mut hidden, &mut on_draw, |visit| {
            stream_content_operations(bytes, |operation| {
                on_op(operation);
                visit(operation);
                true
            })
        })?;
        Ok(parsed.map(|complete| (hidden, complete)))
    }

    fn scan_with_ops(
        &mut self,
        hidden: &mut Vec<usize>,
        on_draw: &mut impl FnMut(Option<&[u8]>, i64, Option<PdfMatrix>, Clip, bool) -> bool,
        drive: impl FnOnce(&mut dyn FnMut(&ContentOperation)) -> Result<Option<bool>>,
    ) -> Result<Option<bool>> {
        let stream = self.streams;
        let mut saw_unencoded_bi = false;
        let mut index = 0usize;
        let Some(complete) = drive(&mut |operation| {
            let current_index = index;
            index += 1;
            saw_unencoded_bi |= operation.operator == "BI"
                && !matches!(operation.operands.as_slice(), [Object::Stream(_)]);
            match operation.operator.as_str() {
                "q" => self.saved.push(TextPaintState {
                    mode: self.mode,
                    ctm: self.ctm,
                    plain: self.plain,
                    clip: self.clip.clone(),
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
                "W" | "W*" => self.path.append(operation, self.ctm),
                "re" | "m" | "l" | "c" | "v" | "y" | "h" if !self.clip.is_empty() => {
                    self.path.append(operation, self.ctm);
                }
                "n" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                    // W and W* only select a winding rule. The entire path is
                    // applied after painting, even across content streams.
                    let path = std::mem::take(&mut self.path);
                    if let Some(rule) = path.rule {
                        self.plain = false;
                        if !self.clip.is_empty() {
                            self.clip = path.intersect(&self.clip, rule);
                        }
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
                    if on_draw(name, self.mode, self.ctm, self.clip.clone(), can_cover)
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
                        hidden.push(current_index);
                        self.hidden = true;
                        self.object_hidden = true;
                    } else {
                        // Modes 4 to 6 paint and clip; mode 7 only clips. A
                        // page without opaque scans has nothing to cover its text.
                        if self.may_cover && (0..=2).contains(&self.mode) {
                            self.uncovered.push((stream, current_index));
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
        })?
        else {
            return Ok(None);
        };
        self.streams += 1;
        // Uncovered text stays the page's own unless a later stream's scan covers it.
        self.painted = self.painted_uncoverable || !self.uncovered.is_empty();
        hidden.sort_unstable();
        // lopdf 0.47 decodes unfiltered inline images as `BI` with a single
        // `Object::Stream` operand and `Content::encode` round-trips them via
        // `encode_inline_image`. Filtered or unrecognized inline images decode
        // with empty operands (their dictionary and payload were skipped), so
        // rewriting a stream that carries one would corrupt the image.
        if !hidden.is_empty() && saw_unencoded_bi {
            self.refuse("hidden text shares a content stream with an inline image");
        }
        Ok(Some(complete))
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

/// The font resource a `Tf` operation selects, if valid.
fn selected_font_name(operation: &ContentOperation) -> Option<&[u8]> {
    (operation.operator == "Tf")
        .then(|| operation.operands.first()?.as_name().ok())
        .flatten()
}

/// What removing a page's earlier OCR text left behind: the fonts the removed
/// EVB layers selected, and those the page's remaining streams select, when
/// every remaining stream could be read.
#[derive(Default)]
pub(crate) struct StrippedOcrText {
    pub(crate) removed_layer_fonts: HashSet<Vec<u8>>,
    pub(crate) kept_fonts: Option<HashSet<Vec<u8>>>,
}

/// Which existing hidden text streams `strip_previous_ocr_text` removes before writing a new EVB layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StripHiddenText {
    /// Remove EVB OCR layer streams and unmarked foreign hidden text (`replace-all`).
    #[default]
    All,
    /// Remove only EVB-marked OCR layer streams; leave other producers' hidden text untouched (`replace-evb`).
    EvbOnly,
    /// If the page has an EVB OCR layer stream, remove only EVB-marked streams and preserve other
    /// producers' hidden text; if it has no EVB layer, remove replaceable foreign hidden text (`missing-only`).
    EvbOnlyIfPresent,
}

impl StripHiddenText {
    pub(crate) fn is_all(&self) -> bool {
        *self == Self::All
    }
}

/// Remove previous OCR text from a page whose dictionary is already in the
/// incremental revision. EVB layers go by their marker. Under `StripHiddenText::All`,
/// hidden text from other producers goes by rendering mode; under `StripHiddenText::EvbOnly`
/// (and `StripHiddenText::EvbOnlyIfPresent` when the page has an EVB stream), non-EVB
/// streams stay untouched.
pub(crate) fn strip_previous_ocr_text(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_id: ObjectId,
    mode: StripHiddenText,
) -> Result<StrippedOcrText> {
    let content_ids = incremental.new_document.get_page_contents(page_id);
    let preserve_foreign = match mode {
        StripHiddenText::All => false,
        StripHiddenText::EvbOnly => true,
        StripHiddenText::EvbOnlyIfPresent => {
            let mut has_evb = false;
            for &content_id in &content_ids {
                if read_content_stream(incremental, structural, content_id)?
                    .is_some_and(|bytes| is_evb_ocr_layer_stream(&bytes))
                {
                    has_evb = true;
                    break;
                }
            }
            has_evb
        }
    };
    let mut kept = Vec::with_capacity(content_ids.len());
    let mut changed = false;
    let mut stripped = StrippedOcrText {
        kept_fonts: Some(HashSet::new()),
        ..StrippedOcrText::default()
    };
    // The page's images and boxes are those the inspection read.
    let cover = PageCover::read(&incremental.previous_document, page_id);
    let mut scan = PageTextScan::with_cover(cover.is_some());
    let mut saw_incomplete_stream = false;
    let mut rewrote_foreign_stream = false;
    for content_id in content_ids {
        let Some(mut bytes) = read_content_stream(incremental, structural, content_id)? else {
            stripped.kept_fonts = None;
            saw_incomplete_stream = true;
            kept.push(content_id);
            continue;
        };
        if is_evb_ocr_layer_stream(&bytes) {
            let mut removed_fonts: HashSet<Vec<u8>> = HashSet::new();
            if let Ok(Some(_)) = stream_content_operations(&mut bytes, |operation| {
                if let Some(font) = selected_font_name(operation) {
                    if !removed_fonts.contains(font) {
                        removed_fonts.insert(font.to_vec());
                    }
                }
                true
            }) {
                stripped.removed_layer_fonts.extend(removed_fonts);
            }
            changed = true;
            continue;
        }
        let mut on_op = |operation: &ContentOperation| {
            if let Some(fonts) = stripped.kept_fonts.as_mut() {
                if let Some(font) = selected_font_name(operation) {
                    if !fonts.contains(font) {
                        fonts.insert(font.to_vec());
                    }
                }
            }
        };
        let parsed = if preserve_foreign {
            stream_content_operations(&mut bytes, |op| {
                on_op(op);
                true
            })?
            .map(|complete| (Vec::new(), complete))
        } else {
            scan.scan_bytes(&mut bytes, on_op, |name, _, ctm, _, can_cover| {
                match (can_cover, name, ctm, cover.as_ref()) {
                    (true, Some(name), Some(ctm), Some(cover)) => {
                        cover.covers(incremental, structural, name, ctm)
                    }
                    _ => false,
                }
            })?
        };
        let Some((hidden, complete)) = parsed else {
            stripped.kept_fonts = None;
            saw_incomplete_stream = true;
            kept.push(content_id);
            continue;
        };
        if !complete {
            saw_incomplete_stream = true;
        }
        if preserve_foreign {
            kept.push(content_id);
            continue;
        }
        if let Some(reason) = scan.unsupported {
            return Err(unsupported_replacement(reason));
        }
        if hidden.is_empty() {
            kept.push(content_id);
            continue;
        }
        if !complete || saw_incomplete_stream {
            return Err(unsupported_replacement(
                "content stream could not be completely decoded for replacement",
            ));
        }
        // Only materialize the full operation list when this stream actually
        // has hidden text to rewrite.
        let Ok((content, rewrite_complete)) = parse_content_with_completeness(&bytes)? else {
            return Err(unsupported_replacement(
                "content stream could not be completely decoded for replacement",
            ));
        };
        if !rewrite_complete {
            return Err(unsupported_replacement(
                "content stream could not be completely decoded for replacement",
            ));
        }
        changed = true;
        rewrote_foreign_stream = true;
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
    if rewrote_foreign_stream && saw_incomplete_stream {
        return Err(unsupported_replacement(
            "content stream could not be completely decoded for replacement",
        ));
    }
    if changed {
        incremental.new_document.get_dictionary_mut(page_id)?.set(
            "Contents",
            Object::Array(kept.into_iter().map(Object::Reference).collect()),
        );
    }
    Ok(stripped)
}

#[path = "ocr_layer_emit.rs"]
mod emit;
pub(crate) use emit::layer_content;
pub(crate) use emit::replace_page_ocr_text;

pub(crate) use crate::ocr_layer::visibility::form_text_omission;

#[cfg(test)]
#[path = "ocr_layer_contents_tests.rs"]
mod tests;
