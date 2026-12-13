//! Content-stream interpreter, Form XObject recursion, `/ActualText` & marked
//! content tracking, and PDF.js-compatible chunk/whitespace/EOL assembly.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use lopdf::{content::Operation, Dictionary, Document, Object, ObjectId, Stream};

use super::annotations::{resolve_appearance_resources, AnnotationAppearance};
use super::fonts::{FontCache, ResolvedFont};
use super::intersector::LinkTextIntersector;
use super::pdf_helpers::{
    normalize_zero, object_to_finite_f64, parse_content_strict, read_and_decode_stream,
    resolve_dict, resolve_name, resolve_number, resolve_object, resolve_stream, LoadedResources,
    Matrix2D,
};
use super::text_run::{classify_glyph_text, run_bidi_transform, TextRun};
use super::{
    Decline, Limits, PdfMarkedContent, PdfTextContent, PdfTextContentEntry, PdfTextItem,
    PdfTextStyle, TextOptions,
};
use crate::pdf_source::{ByteSource, SourcePdf};

const TRACKING_SPACE_FACTOR: f64 = 0.102;
const NOT_A_SPACE_FACTOR: f64 = 0.03;
const NEGATIVE_SPACE_FACTOR: f64 = -0.2;
const SPACE_IN_FLOW_MIN_FACTOR: f64 = 0.102;
const SPACE_IN_FLOW_MAX_FACTOR: f64 = 0.6;
const VERTICAL_SHIFT_RATIO: f64 = 0.25;

#[derive(Clone)]
struct TextState {
    ctm: Matrix2D,
    text_matrix: Matrix2D,
    text_line_matrix: Matrix2D,
    char_spacing: f64,
    word_spacing: f64,
    text_h_scale: f64,
    leading: f64,
    font_size: f64,
    text_rise: f64,
    rendering_mode: i64,
    font_key: Option<Vec<u8>>,
    font: Option<Rc<ResolvedFont>>,
}

impl TextState {
    fn new(ctm: Matrix2D) -> Self {
        Self {
            ctm,
            text_matrix: Matrix2D::IDENTITY,
            text_line_matrix: Matrix2D::IDENTITY,
            char_spacing: 0.0,
            word_spacing: 0.0,
            text_h_scale: 1.0,
            leading: 0.0,
            font_size: 0.0,
            text_rise: 0.0,
            rendering_mode: 0,
            font_key: None,
            font: None,
        }
    }

    fn current_text_transform(&self) -> Result<Matrix2D, Decline> {
        let d = match self.font.as_ref() {
            Some(font) => font.text_height_scale(self.font_size)?,
            None => self.font_size,
        };
        let tsm = Matrix2D {
            a: self.font_size * self.text_h_scale,
            b: 0.0,
            c: 0.0,
            d,
            e: 0.0,
            f: self.text_rise,
        };
        let tm_tsm = tsm.concat_onto(self.text_matrix)?;
        tm_tsm.concat_onto(self.ctm)
    }

    fn translate_text_matrix(&mut self, tx: f64, ty: f64) -> Result<(), Decline> {
        self.text_matrix = self.text_matrix.translate_local(tx, ty)?;
        Ok(())
    }

    fn move_line(&mut self, tx: f64, ty: f64) -> Result<(), Decline> {
        self.text_line_matrix = self.text_line_matrix.translate_local(tx, ty)?;
        self.text_matrix = self.text_line_matrix;
        Ok(())
    }

    fn carriage_return(&mut self) -> Result<(), Decline> {
        self.move_line(0.0, -self.leading)
    }
}

#[derive(Clone, Debug)]
struct PendingChunk {
    initialized: bool,
    str_buf: TextRun,
    total_width: f64,
    total_height: f64,
    width: f64,
    height: f64,
    vertical: bool,
    prev_transform: Option<Matrix2D>,
    prev_text_rise: f64,
    text_advance_scale: f64,
    space_in_flow_min: f64,
    space_in_flow_max: f64,
    tracking_space_min: f64,
    negative_space_max: f64,
    not_a_space: f64,
    transform: Matrix2D,
    font_name: Option<String>,
    has_eol: bool,
    is_actual_text: bool,
    has_content: bool,
    space_count: u32,
    space_width_sum: f64,
    min_space_width: f64,
    max_space_width: f64,
    last_space_gap: Option<f64>,
}

impl PendingChunk {
    fn record_space_width(&mut self, width: f64) {
        if !width.is_finite() || width <= 0.0 {
            return;
        }
        self.space_count = self.space_count.saturating_add(1);
        self.space_width_sum += width;
        if width < self.min_space_width {
            self.min_space_width = width;
        }
        if width > self.max_space_width {
            self.max_space_width = width;
        }
    }

    fn reset_space_metrics(&mut self) {
        self.space_count = 0;
        self.space_width_sum = 0.0;
        self.min_space_width = f64::INFINITY;
        self.max_space_width = 0.0;
        self.last_space_gap = None;
    }
}

impl Default for PendingChunk {
    fn default() -> Self {
        Self {
            initialized: false,
            str_buf: TextRun::default(),
            total_width: 0.0,
            total_height: 0.0,
            width: 0.0,
            height: 0.0,
            vertical: false,
            prev_transform: None,
            prev_text_rise: 0.0,
            text_advance_scale: 1.0,
            space_in_flow_min: 0.0,
            space_in_flow_max: 0.0,
            tracking_space_min: f64::INFINITY,
            negative_space_max: f64::NEG_INFINITY,
            not_a_space: f64::NEG_INFINITY,
            transform: Matrix2D::IDENTITY,
            font_name: None,
            has_eol: false,
            is_actual_text: false,
            has_content: false,
            space_count: 0,
            space_width_sum: 0.0,
            min_space_width: f64::INFINITY,
            max_space_width: 0.0,
            last_space_gap: None,
        }
    }
}

#[derive(Clone, Debug)]
struct ActualTextFrame {
    text: String,
    emitted: bool,
    saw_any_glyph: bool,
}

#[derive(Clone, Debug)]
struct ActiveTextSnapshot {
    font_size: f64,
    font_style_name: Option<String>,
    font_base_name: Option<String>,
    font_vertical: bool,
}

pub(super) struct ExtractionContext<'a> {
    pub(super) options: &'a TextOptions,
    pub(super) view_box: [f64; 4],
    pub(super) lang: Option<String>,
    pub(super) page_id_prefix: String,
    pub(super) limits: Limits,
    pub(super) remaining_content_bytes: usize,
}

pub(super) fn extract_text<S: ByteSource>(
    pdf: &SourcePdf<S>,
    operations: &[Operation],
    resources: &LoadedResources,
    annotation_appearances: &[AnnotationAppearance<'_>],
    context: ExtractionContext<'_>,
    intersector: Option<&mut LinkTextIntersector>,
) -> Result<PdfTextContent, Decline> {
    let mut engine = TextExtractor::new(pdf, context, intersector);
    engine.run_root(operations, resources, annotation_appearances)
}

/// Keep a gap only between readable words. Marked-content entries, empty
/// Forms and repeated omissions must not consume it or add trailing spaces.
#[derive(PartialEq, Eq)]
enum TextEnd {
    LineStart,
    Word,
    Space,
    Omission,
}

struct TextExtractor<'a, 'b, S: ByteSource> {
    pdf: &'a SourcePdf<S>,
    options: &'a TextOptions,
    view_box: [f64; 4],
    lang: Option<String>,
    page_id_prefix: String,
    limits: Limits,
    remaining_content_bytes: usize,
    operations_executed: usize,
    glyphs_left: usize,
    visited_forms: usize,
    form_path: Vec<ObjectId>,
    fonts: FontCache,
    items: Vec<PdfTextContentEntry>,
    output_bytes: usize,
    styles: BTreeMap<String, PdfTextStyle>,
    font_char_widths: HashMap<String, BTreeMap<String, Option<u16>>>,
    has_unsupported_actual_text: bool,
    has_unmapped_text: bool,
    text_end: TextEnd,
    pending_boundary_eol: bool,
    intersector: Option<&'b mut LinkTextIntersector>,
}

impl<'a, 'b, S: ByteSource> TextExtractor<'a, 'b, S> {
    fn new(
        pdf: &'a SourcePdf<S>,
        context: ExtractionContext<'a>,
        intersector: Option<&'b mut LinkTextIntersector>,
    ) -> Self {
        let glyphs_left = context.limits.max_glyphs;
        let max_total_cmap_bytes = context.limits.max_total_cmap_bytes;
        Self {
            pdf,
            options: context.options,
            view_box: context.view_box,
            lang: context.lang,
            page_id_prefix: context.page_id_prefix,
            limits: context.limits,
            remaining_content_bytes: context.remaining_content_bytes,
            operations_executed: 0,
            glyphs_left,
            visited_forms: 0,
            form_path: Vec::new(),
            fonts: FontCache::new(
                max_total_cmap_bytes,
                context.options.apply_actual_text || context.options.omit_unmapped_text,
            ),
            items: Vec::new(),
            output_bytes: 0,
            styles: BTreeMap::new(),
            font_char_widths: HashMap::new(),
            has_unsupported_actual_text: false,
            has_unmapped_text: false,
            text_end: TextEnd::LineStart,
            pending_boundary_eol: false,
            intersector,
        }
    }

    fn run_root(
        &mut self,
        operations: &[Operation],
        resources: &LoadedResources,
        annotation_appearances: &[AnnotationAppearance<'_>],
    ) -> Result<PdfTextContent, Decline> {
        let initial_state = TextState::new(Matrix2D::IDENTITY);
        self.eval_stream(operations, resources, initial_state, None)?;
        for appearance in annotation_appearances {
            self.eval_annotation_appearance(appearance, resources)?;
        }
        let mut styles = std::mem::take(&mut self.styles);
        if self.options.include_char_metrics && self.intersector.is_none() {
            for (name, style) in &mut styles {
                if !style.vertical {
                    if let Some(widths) = self.font_char_widths.remove(name) {
                        style.char_widths = widths
                            .into_iter()
                            .filter_map(|(ch, width)| width.map(|w| (ch, w)))
                            .collect();
                    }
                }
            }
        }
        Ok(PdfTextContent {
            items: std::mem::take(&mut self.items),
            styles,
            lang: self.lang.take(),
            has_unsupported_actual_text: self.has_unsupported_actual_text,
            has_unmapped_text: self.has_unmapped_text,
        })
    }

    fn eval_annotation_appearance(
        &mut self,
        appearance: &AnnotationAppearance<'_>,
        page_resources: &LoadedResources,
    ) -> Result<(), Decline> {
        // Materialize one scope at a time, even if many appearances refer
        // to the same large dictionary.
        let local = resolve_appearance_resources(&self.pdf.document, &appearance.stream.dict)?;
        let bytes = read_and_decode_stream(
            self.pdf,
            appearance.stream_id,
            appearance.stream,
            self.limits.max_total_content_bytes,
            self.remaining_content_bytes,
        )?;
        self.remaining_content_bytes = self
            .remaining_content_bytes
            .checked_sub(bytes.len())
            .ok_or(Decline::BudgetExceeded)?;
        let operations = parse_content_strict(&bytes)?;
        if operations.is_empty() {
            return Ok(());
        }

        let ap_resources = local.as_ref().unwrap_or(page_resources);
        let initial_state = TextState::new(appearance.matrix);
        self.pending_boundary_eol = self.text_end != TextEnd::LineStart;
        if let Some(id) = appearance.stream_id {
            self.form_path.push(id);
        }
        let result = self.eval_stream(&operations, ap_resources, initial_state, None);
        if appearance.stream_id.is_some() {
            self.form_path.pop();
        }
        self.pending_boundary_eol = false;
        result
    }

    fn record_font_char_width(&mut self, style_name: &str, ch: String, em_w: u16) {
        let entry = self
            .font_char_widths
            .entry(style_name.to_string())
            .or_default()
            .entry(ch);
        match entry {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(Some(em_w));
            }
            std::collections::btree_map::Entry::Occupied(mut slot) => {
                if let Some(existing) = *slot.get() {
                    if existing != em_w {
                        slot.insert(None);
                    }
                }
            }
        }
    }

    fn push_entry(&mut self, entry: PdfTextContentEntry) -> Result<(), Decline> {
        if let PdfTextContentEntry::Item(ref item) = entry {
            let new_line = std::mem::take(&mut self.pending_boundary_eol);
            let need_space = self.text_end == TextEnd::Omission
                && !item.str.is_empty()
                && !item.str.starts_with(char::is_whitespace);
            if new_line || need_space {
                self.push_entry_raw(PdfTextContentEntry::Item(PdfTextItem {
                    str: if new_line {
                        String::new()
                    } else {
                        " ".to_string()
                    },
                    dir: "ltr".to_string(),
                    transform: item.transform,
                    width: 0.0,
                    height: 0.0,
                    font_name: item.font_name.clone(),
                    has_eol: new_line,
                    actual_text: false,
                    space_width: None,
                }))?;
            }
            if item.has_eol {
                self.text_end = TextEnd::LineStart;
            } else if item.str.ends_with(char::is_whitespace) {
                self.text_end = TextEnd::Space;
            } else if !item.str.is_empty() {
                self.text_end = TextEnd::Word;
            }
        }
        self.push_entry_raw(entry)
    }

    fn push_entry_raw(&mut self, entry: PdfTextContentEntry) -> Result<(), Decline> {
        if self.intersector.is_some() {
            return Ok(());
        }
        if self.items.len() >= self.limits.max_output_items {
            return Err(Decline::BudgetExceeded);
        }
        if let PdfTextContentEntry::Item(ref item) = entry {
            let added = item.str.len() + usize::from(item.has_eol);
            let next = self.output_bytes.saturating_add(added);
            if next > self.limits.max_output_text_bytes {
                return Err(Decline::BudgetExceeded);
            }
            self.output_bytes = next;
        }
        self.items.push(entry);
        Ok(())
    }

    fn eval_stream(
        &mut self,
        operations: &[Operation],
        resources: &LoadedResources,
        mut state: TextState,
        mut parent_actual_text: Option<&mut ActualTextFrame>,
    ) -> Result<(), Decline> {
        let document = &self.pdf.document;
        let mut stack: Vec<TextState> = Vec::new();
        let mut in_text = false;
        let mut compat_depth = 0usize;
        let mut marked_content_level = 0usize;
        let mut text_marked_content_level: Option<usize> = None;
        let mut actual_text_stack: Vec<Option<ActualTextFrame>> = Vec::new();
        let mut text_actual_text_level: Option<usize> = None;
        let mut chunk = PendingChunk::default();
        let mut current_snapshot: Option<ActiveTextSnapshot> = None;
        let mut two_last_chars = [' ', ' '];
        let mut two_last_chars_pos = 0usize;
        let mut scoped_font_cache: HashMap<Vec<u8>, Rc<ResolvedFont>> = HashMap::new();

        for operation in operations {
            self.operations_executed += 1;
            if self.operations_executed > self.limits.max_operations {
                return Err(Decline::BudgetExceeded);
            }
            let op = operation.operator.as_str();
            let operands = operation.operands.as_slice();

            match op {
                "q" => {
                    require_empty_operands(operands)?;
                    if in_text {
                        return Err(Decline::InvalidNesting);
                    }
                    if stack.len() >= self.limits.max_graphics_state_depth {
                        return Err(Decline::BudgetExceeded);
                    }
                    stack.push(state.clone());
                }
                "Q" => {
                    require_empty_operands(operands)?;
                    if in_text {
                        return Err(Decline::InvalidNesting);
                    }
                    state = stack.pop().ok_or(Decline::InvalidNesting)?;
                }
                "cm" => {
                    if in_text {
                        return Err(Decline::InvalidNesting);
                    }
                    let m = Matrix2D::from_operands(operands).ok_or(Decline::MalformedOperator)?;
                    state.ctm = m.concat_onto(state.ctm)?;
                }
                "gs" => {
                    let [Object::Name(gs_name)] = operands else {
                        return Err(Decline::MalformedOperator);
                    };
                    let raw_gs = resources
                        .ext_g_states
                        .get(gs_name)
                        .ok_or(Decline::MalformedExtGState)?;
                    let (_, gs_dict) =
                        resolve_dict(document, raw_gs).ok_or(Decline::MalformedExtGState)?;
                    if let Ok(raw_font) = gs_dict.get(b"Font") {
                        let (_, resolved_font_entry) = resolve_object(document, raw_font)
                            .ok_or(Decline::MalformedExtGState)?;
                        if !matches!(resolved_font_entry, Object::Null) {
                            let items = resolved_font_entry
                                .as_array()
                                .map_err(|_| Decline::MalformedExtGState)?;
                            if items.len() != 2 {
                                return Err(Decline::MalformedExtGState);
                            }
                            let size = resolve_number(document, &items[1])
                                .ok_or(Decline::MalformedExtGState)?;
                            self.flush_chunk(&mut chunk)?;
                            let resolved = self.fonts.resolve(self.pdf, &items[0])?;
                            state.font_key = None;
                            state.font = Some(resolved);
                            state.font_size = size;
                        }
                    }
                }
                "BT" => {
                    require_empty_operands(operands)?;
                    if in_text {
                        return Err(Decline::InvalidNesting);
                    }
                    in_text = true;
                    state.text_matrix = Matrix2D::IDENTITY;
                    state.text_line_matrix = Matrix2D::IDENTITY;
                    text_marked_content_level = Some(marked_content_level);
                    text_actual_text_level = Some(actual_text_stack.len());
                }
                "ET" => {
                    require_empty_operands(operands)?;
                    if !in_text {
                        return Err(Decline::InvalidNesting);
                    }
                    if text_marked_content_level
                        .take()
                        .is_some_and(|level| marked_content_level != level)
                    {
                        return Err(Decline::InvalidNesting);
                    }
                    if text_actual_text_level
                        .take()
                        .is_some_and(|level| actual_text_stack.len() != level)
                    {
                        return Err(Decline::InvalidNesting);
                    }
                    in_text = false;
                }
                "Tf" => {
                    let [Object::Name(font_name), size_obj] = operands else {
                        return Err(Decline::MalformedOperator);
                    };
                    let size = object_to_finite_f64(size_obj).ok_or(Decline::MalformedOperator)?;
                    if state.font.is_some()
                        && state.font_key.as_deref() == Some(font_name.as_slice())
                        && state.font_size == size
                    {
                        continue;
                    }
                    state.font_key = Some(font_name.clone());
                    state.font_size = size;
                    state.font = scoped_font_cache.get(font_name).cloned();
                }
                "Tc" => {
                    state.char_spacing = single_number_operand(operands)?;
                }
                "Tw" => {
                    state.word_spacing = single_number_operand(operands)?;
                }
                "Tz" => {
                    state.text_h_scale = single_number_operand(operands)? / 100.0;
                }
                "TL" => {
                    state.leading = single_number_operand(operands)?;
                }
                "Ts" => {
                    state.text_rise = single_number_operand(operands)?;
                }
                "Tr" => {
                    let mode_f = single_number_operand(operands)?;
                    if mode_f.fract() != 0.0 || !(0.0..=7.0).contains(&mode_f) {
                        return Err(Decline::MalformedOperator);
                    }
                    state.rendering_mode = mode_f as i64;
                }
                "Tm" => {
                    require_in_text(in_text)?;
                    let m = Matrix2D::from_operands(operands).ok_or(Decline::MalformedOperator)?;
                    state.text_matrix = m;
                    state.text_line_matrix = m;
                    update_advance_scale(&state, &mut chunk);
                }
                "Td" | "TD" => {
                    require_in_text(in_text)?;
                    if operands.len() != 2 {
                        return Err(Decline::MalformedOperator);
                    }
                    let tx =
                        object_to_finite_f64(&operands[0]).ok_or(Decline::MalformedOperator)?;
                    let ty =
                        object_to_finite_f64(&operands[1]).ok_or(Decline::MalformedOperator)?;
                    if op == "TD" {
                        state.leading = -ty;
                    }
                    state.move_line(tx, ty)?;
                }
                "T*" => {
                    require_in_text(in_text)?;
                    require_empty_operands(operands)?;
                    state.carriage_return()?;
                }
                "Tj" => {
                    require_in_text(in_text)?;
                    let [Object::String(bytes, _)] = operands else {
                        return Err(Decline::MalformedOperator);
                    };
                    self.ensure_state_font(&mut state, resources, &mut scoped_font_cache)?;
                    self.build_text_content_item(
                        &mut state,
                        &mut current_snapshot,
                        &mut chunk,
                        &mut two_last_chars,
                        &mut two_last_chars_pos,
                        active_actual_text_mut(&mut parent_actual_text, &mut actual_text_stack),
                        bytes,
                        0.0,
                    )?;
                }
                "TJ" => {
                    require_in_text(in_text)?;
                    let [Object::Array(items)] = operands else {
                        return Err(Decline::MalformedOperator);
                    };
                    if items.len() > self.limits.max_tj_array_len {
                        return Err(Decline::BudgetExceeded);
                    }
                    self.ensure_state_font(&mut state, resources, &mut scoped_font_cache)?;
                    let is_vertical = state
                        .font
                        .as_ref()
                        .ok_or(Decline::ShowWithoutFont)?
                        .is_vertical();
                    let space_factor =
                        (if is_vertical { 1.0 } else { -1.0 }) * state.font_size / 1000.0;
                    let mut buf: Vec<u8> = Vec::new();
                    for item in items {
                        match item {
                            Object::String(s, _) => buf.extend_from_slice(s),
                            Object::Integer(_) | Object::Real(_) => {
                                let num =
                                    object_to_finite_f64(item).ok_or(Decline::MalformedOperator)?;
                                if num != 0.0 {
                                    let run = std::mem::take(&mut buf);
                                    self.build_text_content_item(
                                        &mut state,
                                        &mut current_snapshot,
                                        &mut chunk,
                                        &mut two_last_chars,
                                        &mut two_last_chars_pos,
                                        active_actual_text_mut(
                                            &mut parent_actual_text,
                                            &mut actual_text_stack,
                                        ),
                                        &run,
                                        num * space_factor,
                                    )?;
                                }
                            }
                            _ => return Err(Decline::MalformedOperator),
                        }
                    }
                    if !buf.is_empty() {
                        self.build_text_content_item(
                            &mut state,
                            &mut current_snapshot,
                            &mut chunk,
                            &mut two_last_chars,
                            &mut two_last_chars_pos,
                            active_actual_text_mut(&mut parent_actual_text, &mut actual_text_stack),
                            &buf,
                            0.0,
                        )?;
                    }
                }
                "'" => {
                    require_in_text(in_text)?;
                    let [Object::String(bytes, _)] = operands else {
                        return Err(Decline::MalformedOperator);
                    };
                    self.ensure_state_font(&mut state, resources, &mut scoped_font_cache)?;
                    state.carriage_return()?;
                    self.build_text_content_item(
                        &mut state,
                        &mut current_snapshot,
                        &mut chunk,
                        &mut two_last_chars,
                        &mut two_last_chars_pos,
                        active_actual_text_mut(&mut parent_actual_text, &mut actual_text_stack),
                        bytes,
                        0.0,
                    )?;
                }
                "\"" => {
                    require_in_text(in_text)?;
                    let [aw_obj, ac_obj, Object::String(bytes, _)] = operands else {
                        return Err(Decline::MalformedOperator);
                    };
                    let aw = object_to_finite_f64(aw_obj).ok_or(Decline::MalformedOperator)?;
                    let ac = object_to_finite_f64(ac_obj).ok_or(Decline::MalformedOperator)?;
                    self.ensure_state_font(&mut state, resources, &mut scoped_font_cache)?;
                    state.word_spacing = aw;
                    state.char_spacing = ac;
                    state.carriage_return()?;
                    self.build_text_content_item(
                        &mut state,
                        &mut current_snapshot,
                        &mut chunk,
                        &mut two_last_chars,
                        &mut two_last_chars_pos,
                        active_actual_text_mut(&mut parent_actual_text, &mut actual_text_stack),
                        bytes,
                        0.0,
                    )?;
                }
                "BMC" => {
                    let [Object::Name(tag)] = operands else {
                        return Err(Decline::MalformedOperator);
                    };
                    if marked_content_level >= self.limits.max_marked_content_depth
                        || actual_text_stack.len() >= self.limits.max_marked_content_depth
                    {
                        return Err(Decline::BudgetExceeded);
                    }
                    let has_active_at =
                        has_active_actual_text(&parent_actual_text, &actual_text_stack);
                    if !self.options.apply_actual_text
                        || self.options.include_marked_content
                        || !has_active_at
                    {
                        self.flush_chunk(&mut chunk)?;
                    }
                    marked_content_level += 1;
                    if self.options.include_marked_content {
                        self.push_entry(PdfTextContentEntry::MarkedContent(PdfMarkedContent {
                            kind: "beginMarkedContent",
                            id: None,
                            tag: Some(String::from_utf8_lossy(tag).into_owned()),
                        }))?;
                    }
                    if self.options.apply_actual_text {
                        actual_text_stack.push(None);
                    }
                }
                "BDC" => {
                    let [Object::Name(tag), props_arg] = operands else {
                        return Err(Decline::MalformedOperator);
                    };
                    if marked_content_level >= self.limits.max_marked_content_depth
                        || actual_text_stack.len() >= self.limits.max_marked_content_depth
                    {
                        return Err(Decline::BudgetExceeded);
                    }
                    let has_active_at =
                        has_active_actual_text(&parent_actual_text, &actual_text_stack);
                    let needs_mcid = self.options.include_marked_content;
                    let needs_actual_text = self.options.apply_actual_text && !has_active_at;
                    let props_dict = if needs_mcid || needs_actual_text {
                        resolve_marked_content_props(document, resources, props_arg)?
                    } else {
                        None
                    };
                    if !self.options.apply_actual_text
                        || self.options.include_marked_content
                        || !has_active_at
                    {
                        self.flush_chunk(&mut chunk)?;
                    }
                    marked_content_level += 1;
                    if self.options.include_marked_content {
                        let mcid = props_dict
                            .and_then(|d| d.get(b"MCID").ok())
                            .and_then(|v| resolve_object(document, v))
                            .and_then(|(_, o)| o.as_i64().ok());
                        self.push_entry(PdfTextContentEntry::MarkedContent(PdfMarkedContent {
                            kind: "beginMarkedContentProps",
                            id: mcid.map(|m| format!("{}_mc{m}", self.page_id_prefix)),
                            tag: Some(String::from_utf8_lossy(tag).into_owned()),
                        }))?;
                    }
                    if self.options.apply_actual_text {
                        if has_active_at {
                            actual_text_stack.push(None);
                        } else if let Some(raw_at) =
                            props_dict.and_then(|d| d.get(b"ActualText").ok())
                        {
                            let (_, resolved_at) = resolve_object(document, raw_at)
                                .ok_or(Decline::UnsupportedMarkedContent)?;
                            match crate::annotations::pdf_string_to_text(resolved_at) {
                                Some(text) => {
                                    actual_text_stack.push(Some(ActualTextFrame {
                                        text,
                                        emitted: false,
                                        saw_any_glyph: false,
                                    }));
                                }
                                None => {
                                    self.has_unsupported_actual_text = true;
                                    actual_text_stack.push(None);
                                }
                            }
                        } else {
                            actual_text_stack.push(None);
                        }
                    }
                }
                "EMC" => {
                    require_empty_operands(operands)?;
                    if marked_content_level == 0 {
                        return Err(Decline::InvalidNesting);
                    }
                    if text_marked_content_level.is_some_and(|level| marked_content_level <= level)
                    {
                        return Err(Decline::InvalidNesting);
                    }
                    let closing = if self.options.apply_actual_text {
                        actual_text_stack.pop().flatten()
                    } else {
                        None
                    };
                    if let Some(frame) = closing {
                        self.close_actual_text_frame(frame, &mut chunk)?;
                    } else if !self.options.apply_actual_text
                        || self.options.include_marked_content
                        || !has_active_actual_text(&parent_actual_text, &actual_text_stack)
                    {
                        self.flush_chunk(&mut chunk)?;
                    }
                    marked_content_level -= 1;
                    if self.options.include_marked_content {
                        self.push_entry(PdfTextContentEntry::MarkedContent(PdfMarkedContent {
                            kind: "endMarkedContent",
                            id: None,
                            tag: None,
                        }))?;
                    }
                }
                "MP" => {
                    if !matches!(operands, [Object::Name(_)]) {
                        return Err(Decline::MalformedOperator);
                    }
                }
                "DP" => {
                    if !matches!(
                        operands,
                        [Object::Name(_), Object::Name(_) | Object::Dictionary(_)]
                    ) {
                        return Err(Decline::MalformedOperator);
                    }
                }
                "Do" => {
                    if in_text {
                        return Err(Decline::InvalidNesting);
                    }
                    let [Object::Name(xobj_name)] = operands else {
                        return Err(Decline::MalformedOperator);
                    };
                    self.flush_chunk(&mut chunk)?;
                    let raw_xobj = resources
                        .xobjects
                        .get(xobj_name)
                        .ok_or(Decline::UnsupportedXObject)?;
                    let (xobj_id, xobj_stream) =
                        resolve_stream(document, raw_xobj).ok_or(Decline::UnsupportedXObject)?;
                    let subtype = xobj_stream
                        .dict
                        .get(b"Subtype")
                        .ok()
                        .and_then(|v| resolve_name(document, v))
                        .ok_or(Decline::UnsupportedXObject)?;
                    match subtype {
                        b"Image" | b"PS" => {}
                        b"Form" => {
                            let active_scope = active_actual_text_mut(
                                &mut parent_actual_text,
                                &mut actual_text_stack,
                            );
                            self.walk_form_xobject(
                                xobj_stream,
                                xobj_id,
                                &state,
                                resources,
                                active_scope,
                            )?;
                        }
                        _ => return Err(Decline::UnsupportedXObject),
                    }
                }
                "BX" => {
                    require_empty_operands(operands)?;
                    if compat_depth >= self.limits.max_compat_depth {
                        return Err(Decline::BudgetExceeded);
                    }
                    compat_depth += 1;
                }
                "EX" => {
                    require_empty_operands(operands)?;
                    if compat_depth == 0 {
                        return Err(Decline::InvalidNesting);
                    }
                    compat_depth -= 1;
                }
                // Known non-text PDF graphics/path/color/inline-image operators.
                "w" | "J" | "j" | "M" | "d" | "ri" | "i" | "m" | "l" | "c" | "v" | "y" | "h"
                | "re" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" | "W"
                | "W*" | "CS" | "cs" | "SC" | "SCN" | "sc" | "scn" | "G" | "g" | "RG" | "rg"
                | "K" | "k" | "sh" | "BI" => {}
                _ if compat_depth > 0 => {}
                _ => return Err(Decline::MalformedOperator),
            }
        }

        if in_text || !stack.is_empty() || marked_content_level != 0 || compat_depth != 0 {
            return Err(Decline::InvalidNesting);
        }

        self.flush_chunk(&mut chunk)?;
        Ok(())
    }

    fn walk_form_xobject(
        &mut self,
        stream: &Stream,
        object_id: Option<ObjectId>,
        parent_state: &TextState,
        parent_resources: &LoadedResources,
        parent_actual_text: Option<&mut ActualTextFrame>,
    ) -> Result<(), Decline> {
        let document = &self.pdf.document;
        if let Some(id) = object_id {
            if self.form_path.contains(&id) {
                return Err(Decline::UnsupportedXObject);
            }
        }
        if self.form_path.len() >= self.limits.max_form_depth {
            return Err(Decline::BudgetExceeded);
        }
        if self.visited_forms >= self.limits.max_visited_forms {
            return Err(Decline::BudgetExceeded);
        }
        self.visited_forms += 1;

        let form_matrix = match stream.dict.get(b"Matrix") {
            Err(_) => Matrix2D::IDENTITY,
            Ok(raw) => {
                let (_, resolved) =
                    resolve_object(document, raw).ok_or(Decline::UnsupportedXObject)?;
                match resolved {
                    Object::Null => Matrix2D::IDENTITY,
                    Object::Array(items) => {
                        Matrix2D::from_array(document, items).ok_or(Decline::UnsupportedXObject)?
                    }
                    _ => return Err(Decline::UnsupportedXObject),
                }
            }
        };

        let owned_resources = match stream.dict.get(b"Resources") {
            Err(_) => None,
            Ok(raw) => {
                let (_, resolved) =
                    resolve_object(document, raw).ok_or(Decline::UnsupportedXObject)?;
                match resolved {
                    Object::Null => None,
                    Object::Dictionary(dict) => {
                        Some(LoadedResources::from_dictionary(document, dict)?)
                    }
                    _ => return Err(Decline::UnsupportedXObject),
                }
            }
        };

        let bytes = read_and_decode_stream(
            self.pdf,
            object_id,
            stream,
            self.limits.max_total_content_bytes,
            self.remaining_content_bytes,
        )?;
        self.remaining_content_bytes = self
            .remaining_content_bytes
            .checked_sub(bytes.len())
            .ok_or(Decline::BudgetExceeded)?;

        let operations = parse_content_strict(&bytes)?;

        let mut child_state = parent_state.clone();
        child_state.ctm = form_matrix.concat_onto(parent_state.ctm)?;
        if owned_resources.is_some() {
            // Clear font_key when entering a Form with its own /Resources so
            // a `Tf` naming `/F1` resolves against the Form's font dictionary.
            child_state.font_key = None;
        }
        let child_resources = owned_resources.as_ref().unwrap_or(parent_resources);

        if let Some(id) = object_id {
            self.form_path.push(id);
        }
        let result = self.eval_stream(
            &operations,
            child_resources,
            child_state,
            parent_actual_text,
        );
        if object_id.is_some() {
            self.form_path.pop();
        }
        result
    }

    fn ensure_state_font(
        &mut self,
        state: &mut TextState,
        resources: &LoadedResources,
        scoped_cache: &mut HashMap<Vec<u8>, Rc<ResolvedFont>>,
    ) -> Result<(), Decline> {
        if state.font.is_some() {
            return Ok(());
        }
        let key = state.font_key.as_ref().ok_or(Decline::ShowWithoutFont)?;
        if let Some(cached) = scoped_cache.get(key) {
            state.font = Some(Rc::clone(cached));
            return Ok(());
        }
        let font_obj = resources.fonts.get(key).ok_or(Decline::UnsupportedFont)?;
        let resolved = self.fonts.resolve(self.pdf, font_obj)?;
        scoped_cache.insert(key.clone(), Rc::clone(&resolved));
        state.font = Some(resolved);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn build_text_content_item(
        &mut self,
        state: &mut TextState,
        current_snapshot: &mut Option<ActiveTextSnapshot>,
        chunk: &mut PendingChunk,
        two_last_chars: &mut [char; 2],
        two_last_chars_pos: &mut usize,
        active_actual_text: Option<&mut ActualTextFrame>,
        raw_bytes: &[u8],
        extra_spacing: f64,
    ) -> Result<(), Decline> {
        let font = Rc::clone(state.font.as_ref().ok_or(Decline::ShowWithoutFont)?);
        let vertical = font.is_vertical();
        let needs_font_flush = match current_snapshot.as_ref() {
            None => true,
            Some(prev) => {
                prev.font_size != state.font_size
                    || (prev.font_style_name.as_deref() != Some(font.style_name.as_str())
                        && (prev.font_base_name.as_deref() != Some(font.base_name.as_str())
                            || prev.font_vertical != vertical))
            }
        };
        if needs_font_flush {
            self.flush_chunk(chunk)?;
            *current_snapshot = Some(ActiveTextSnapshot {
                font_size: state.font_size,
                font_style_name: Some(font.style_name.clone()),
                font_base_name: Some(font.base_name.clone()),
                font_vertical: vertical,
            });
        }

        let base_char_spacing = if vertical {
            -state.char_spacing
        } else {
            state.char_spacing
        };
        if raw_bytes.is_empty() {
            let char_spacing = base_char_spacing + extra_spacing;
            if char_spacing != 0.0 {
                if !vertical {
                    state.translate_text_matrix(char_spacing * state.text_h_scale, 0.0)?;
                } else {
                    state.translate_text_matrix(0.0, -char_spacing)?;
                }
            }
            return Ok(());
        }

        let scale = font.advance_scale(state.font_size)?;

        if let Some(at_frame) = active_actual_text {
            let glyphs = font.measure_codes_for_actual_text(raw_bytes, &mut self.glyphs_left)?;
            let count = glyphs.len();
            for (i, (code, glyph_width)) in glyphs.into_iter().enumerate() {
                at_frame.saw_any_glyph = true;
                let mut char_spacing =
                    base_char_spacing + if i + 1 == count { extra_spacing } else { 0.0 };
                let scaled_dim = glyph_width * scale;
                if !scaled_dim.is_finite() {
                    return Err(Decline::SingularOrNonFiniteTransform);
                }
                if font.word_spacing_applies(code) {
                    char_spacing += state.word_spacing;
                }
                if at_frame.text.is_empty() {
                    if !vertical {
                        state.translate_text_matrix(
                            (scaled_dim + char_spacing) * state.text_h_scale,
                            0.0,
                        )?;
                    } else {
                        state.translate_text_matrix(0.0, scaled_dim - char_spacing)?;
                    }
                    continue;
                }
                if !at_frame.emitted {
                    if !self.compare_with_last_position(
                        state,
                        chunk,
                        two_last_chars,
                        two_last_chars_pos,
                        scaled_dim,
                    )? {
                        if !vertical {
                            state.translate_text_matrix(
                                (scaled_dim + char_spacing) * state.text_h_scale,
                                0.0,
                            )?;
                        } else {
                            state.translate_text_matrix(0.0, scaled_dim - char_spacing)?;
                        }
                        continue;
                    }
                    if should_add_whitespace(two_last_chars, *two_last_chars_pos) {
                        reset_last_chars(two_last_chars, two_last_chars_pos);
                        let trm = state.current_text_transform()?;
                        self.push_whitespace(0.0, 0.0, trm, Some(font.style_name.clone()))?;
                    }
                    self.ensure_chunk(state, &font, chunk)?;
                    chunk.is_actual_text = true;
                    chunk.str_buf.push_glyph(
                        &at_frame.text,
                        self.options.disable_normalization,
                        false,
                    );
                    chunk.has_content = true;
                    at_frame.emitted = true;
                    if let Some(last_ch) = at_frame.text.chars().last() {
                        if !last_ch.is_whitespace() {
                            save_last_char(two_last_chars, two_last_chars_pos, last_ch);
                        } else {
                            reset_last_chars(two_last_chars, two_last_chars_pos);
                        }
                    } else {
                        reset_last_chars(two_last_chars, two_last_chars_pos);
                    }
                    if !vertical {
                        let h_dim = scaled_dim * state.text_h_scale;
                        state.translate_text_matrix(h_dim, 0.0)?;
                        chunk.width += h_dim;
                    } else {
                        state.translate_text_matrix(0.0, scaled_dim)?;
                        chunk.height += scaled_dim.abs();
                    }
                    if scaled_dim != 0.0 {
                        chunk.prev_transform = Some(state.current_text_transform()?);
                        chunk.prev_text_rise = state.text_rise;
                    }
                    if char_spacing != 0.0 {
                        if !vertical {
                            state.translate_text_matrix(char_spacing * state.text_h_scale, 0.0)?;
                        } else {
                            state.translate_text_matrix(0.0, -char_spacing)?;
                        }
                    }
                    continue;
                }
                if !vertical {
                    let h_dim = scaled_dim * state.text_h_scale;
                    state.translate_text_matrix(h_dim, 0.0)?;
                    if chunk.initialized && chunk.is_actual_text {
                        chunk.width += h_dim;
                    }
                } else {
                    state.translate_text_matrix(0.0, scaled_dim)?;
                    if chunk.initialized && chunk.is_actual_text {
                        chunk.height += scaled_dim.abs();
                    }
                }
                if scaled_dim != 0.0 {
                    chunk.prev_transform = Some(state.current_text_transform()?);
                    chunk.prev_text_rise = state.text_rise;
                }
                if char_spacing != 0.0 {
                    if !vertical {
                        state.translate_text_matrix(char_spacing * state.text_h_scale, 0.0)?;
                    } else {
                        state.translate_text_matrix(0.0, -char_spacing)?;
                    }
                }
            }
            return Ok(());
        }

        let glyphs = font.decode_codes(
            raw_bytes,
            &mut self.glyphs_left,
            self.options.omit_unmapped_text,
        )?;
        let count = glyphs.len();
        for (i, glyph) in glyphs.into_iter().enumerate() {
            let omitted = glyph.text.is_none();
            let glyph_unicode = glyph.text.unwrap_or_default();
            let category = classify_glyph_text(&glyph_unicode);
            if category.is_invisible_format_mark {
                continue;
            }
            let mut char_spacing =
                base_char_spacing + if i + 1 == count { extra_spacing } else { 0.0 };
            let mut scaled_dim = glyph.advance * scale;
            if !scaled_dim.is_finite() {
                return Err(Decline::SingularOrNonFiniteTransform);
            }
            if font.word_spacing_applies(glyph.code) {
                char_spacing += state.word_spacing;
            }
            if category.is_whitespace || omitted {
                if omitted {
                    self.has_unmapped_text = true;
                    self.flush_chunk(chunk)?;
                    reset_last_chars(two_last_chars, two_last_chars_pos);
                    if self.text_end == TextEnd::Word {
                        self.text_end = TextEnd::Omission;
                    }
                } else {
                    if self.options.include_char_metrics
                        && !vertical
                        && self.intersector.is_none()
                        && glyph_unicode == " "
                    {
                        if let Some(em_w) = font.em_advance(glyph.advance) {
                            self.record_font_char_width(&font.style_name, " ".to_string(), em_w);
                        }
                    }
                    save_last_char(two_last_chars, two_last_chars_pos, ' ');
                }
                if vertical {
                    state.translate_text_matrix(0.0, scaled_dim - char_spacing)?;
                } else {
                    state.translate_text_matrix(
                        (scaled_dim + char_spacing) * state.text_h_scale,
                        0.0,
                    )?;
                }
                continue;
            }
            if !category.is_zero_width_diacritic
                && !self.compare_with_last_position(
                    state,
                    chunk,
                    two_last_chars,
                    two_last_chars_pos,
                    scaled_dim,
                )?
            {
                if !vertical {
                    state.translate_text_matrix(scaled_dim * state.text_h_scale, 0.0)?;
                } else {
                    state.translate_text_matrix(0.0, scaled_dim)?;
                }
                continue;
            }
            self.ensure_chunk(state, &font, chunk)?;
            if category.is_zero_width_diacritic {
                scaled_dim = 0.0;
            }
            let trm_before = if self.intersector.is_some() {
                Some(state.current_text_transform()?)
            } else {
                None
            };
            let advanced;
            if !vertical {
                let h_dim = scaled_dim * state.text_h_scale;
                state.translate_text_matrix(h_dim, 0.0)?;
                chunk.width += h_dim;
                advanced = h_dim != 0.0;
                if advanced {
                    chunk.prev_transform = Some(state.current_text_transform()?);
                    chunk.prev_text_rise = state.text_rise;
                }
            } else {
                state.translate_text_matrix(0.0, scaled_dim)?;
                let v_dim = scaled_dim.abs();
                chunk.height += v_dim;
                advanced = v_dim != 0.0;
                if advanced {
                    chunk.prev_transform = Some(state.current_text_transform()?);
                    chunk.prev_text_rise = state.text_rise;
                }
            }
            let last_ch = glyph_unicode.chars().last().unwrap_or(' ');
            let pending_space = save_last_char(two_last_chars, two_last_chars_pos, last_ch);
            if let Some(intersector) = self.intersector.as_deref_mut() {
                if pending_space {
                    intersector.add_extra_char(" ");
                }
                let before = trm_before.unwrap();
                let after = if advanced {
                    chunk.prev_transform.unwrap_or(before)
                } else {
                    before
                };
                let mid_x = 0.5 * (before.e + after.e);
                let mid_y = 0.5 * (before.f + after.f);
                intersector.add_glyph(mid_x, mid_y, &glyph_unicode)?;
                chunk.has_content = true;
            } else {
                if pending_space {
                    chunk.str_buf.push_space();
                    if let Some(gap) = chunk.last_space_gap.take() {
                        chunk.record_space_width(gap);
                    }
                }
                if self.options.include_char_metrics && !vertical {
                    let mut chars = glyph_unicode.chars();
                    if let (Some(ch), None) = (chars.next(), chars.next()) {
                        let em_w = if category.is_zero_width_diacritic {
                            Some(0)
                        } else {
                            font.em_advance(glyph.advance)
                        };
                        if let Some(em_w) = em_w {
                            self.record_font_char_width(&font.style_name, ch.to_string(), em_w);
                        }
                    }
                }
                chunk.str_buf.push_glyph(
                    &glyph_unicode,
                    self.options.disable_normalization,
                    glyph.from_encoding,
                );
                chunk.has_content = true;
            }
            if char_spacing != 0.0 {
                if !vertical {
                    state.translate_text_matrix(char_spacing * state.text_h_scale, 0.0)?;
                } else {
                    state.translate_text_matrix(0.0, -char_spacing)?;
                }
            }
        }
        Ok(())
    }

    fn ensure_chunk(
        &mut self,
        state: &TextState,
        font: &ResolvedFont,
        chunk: &mut PendingChunk,
    ) -> Result<(), Decline> {
        if chunk.initialized {
            return Ok(());
        }
        if self.intersector.is_none() {
            self.styles
                .entry(font.style_name.clone())
                .or_insert_with(|| font.style.clone());
            chunk.font_name = Some(font.style_name.clone());
        } else {
            chunk.font_name = None;
        }
        let trm = state.current_text_transform()?;
        chunk.transform = trm;
        if !font.is_vertical() {
            chunk.width = 0.0;
            chunk.total_width = 0.0;
            chunk.height = trm.c.hypot(trm.d);
            chunk.total_height = chunk.height;
            chunk.vertical = false;
        } else {
            chunk.width = trm.a.hypot(trm.b);
            chunk.total_width = chunk.width;
            chunk.height = 0.0;
            chunk.total_height = 0.0;
            chunk.vertical = true;
        }
        let scale_line_x = state.text_line_matrix.a.hypot(state.text_line_matrix.b);
        let scale_ctm_x = state.ctm.a.hypot(state.ctm.b);
        chunk.text_advance_scale = scale_ctm_x * scale_line_x;
        let fs = state.font_size;
        chunk.tracking_space_min = fs * TRACKING_SPACE_FACTOR;
        chunk.not_a_space = fs * NOT_A_SPACE_FACTOR;
        chunk.negative_space_max = fs * NEGATIVE_SPACE_FACTOR;
        chunk.space_in_flow_min = fs * SPACE_IN_FLOW_MIN_FACTOR;
        chunk.space_in_flow_max = fs * SPACE_IN_FLOW_MAX_FACTOR;
        chunk.has_eol = false;
        chunk.is_actual_text = false;
        chunk.has_content = false;
        chunk.reset_space_metrics();
        chunk.initialized = true;
        Ok(())
    }

    fn compare_with_last_position(
        &mut self,
        state: &TextState,
        chunk: &mut PendingChunk,
        two_last_chars: &mut [char; 2],
        two_last_chars_pos: &mut usize,
        glyph_width: f64,
    ) -> Result<bool, Decline> {
        let is_vertical = state.font.as_ref().is_some_and(|f| f.is_vertical());
        let current_trm = state.current_text_transform()?;
        let mut pos_x = current_trm.e;
        let mut pos_y = current_trm.f;
        let [vx0, vy0, vx1, vy1] = self.view_box;
        let (min_x, max_x) = (vx0.min(vx1), vx0.max(vx1));
        let (min_y, max_y) = (vy0.min(vy1), vy0.max(vy1));
        if is_vertical {
            if pos_x < min_x || pos_x > max_x || pos_y + glyph_width < min_y || pos_y > max_y {
                return Ok(false);
            }
        } else if pos_x + glyph_width < min_x || pos_x > max_x || pos_y < min_y || pos_y > max_y {
            return Ok(false);
        }
        let Some(prev_trm) = chunk.prev_transform else {
            return Ok(true);
        };
        let mut last_pos_x = prev_trm.e;
        let mut last_pos_y = prev_trm.f;
        if last_pos_x == pos_x && last_pos_y == pos_y {
            return Ok(true);
        }
        let rotate = if current_trm.a != 0.0 && current_trm.b == 0.0 && current_trm.c == 0.0 {
            if current_trm.a > 0.0 {
                0
            } else {
                180
            }
        } else if current_trm.b != 0.0 && current_trm.a == 0.0 && current_trm.d == 0.0 {
            if current_trm.b > 0.0 {
                90
            } else {
                270
            }
        } else {
            -1
        };
        match rotate {
            0 => {}
            90 => {
                std::mem::swap(&mut pos_x, &mut pos_y);
                std::mem::swap(&mut last_pos_x, &mut last_pos_y);
            }
            180 => {
                pos_x = -pos_x;
                pos_y = -pos_y;
                last_pos_x = -last_pos_x;
                last_pos_y = -last_pos_y;
            }
            270 => {
                let (px, py) = (-pos_y, -pos_x);
                let (lx, ly) = (-last_pos_y, -last_pos_x);
                pos_x = px;
                pos_y = py;
                last_pos_x = lx;
                last_pos_y = ly;
            }
            _ => {
                let (px, py) = apply_inverse_rotation(pos_x, pos_y, current_trm, is_vertical);
                let (lx, ly) =
                    apply_inverse_rotation(last_pos_x, last_pos_y, prev_trm, is_vertical);
                pos_x = px;
                pos_y = py;
                last_pos_x = lx;
                last_pos_y = ly;
            }
        }

        let advance_scale = if chunk.text_advance_scale != 0.0 {
            chunk.text_advance_scale
        } else {
            1.0
        };

        if is_vertical {
            let advance_y = (last_pos_y - pos_y) / advance_scale;
            let advance_x = pos_x - last_pos_x;
            let raw_h = if chunk.height != 0.0 {
                chunk.height
            } else {
                chunk.total_height
            };
            let text_orientation = if raw_h > 0.0 {
                1.0
            } else if raw_h < 0.0 {
                -1.0
            } else {
                0.0
            };

            if advance_y < text_orientation * chunk.negative_space_max {
                if advance_x.abs() > 0.5 * chunk.width {
                    self.append_eol(state, chunk, two_last_chars, two_last_chars_pos)?;
                    return Ok(true);
                }
                reset_last_chars(two_last_chars, two_last_chars_pos);
                self.flush_chunk(chunk)?;
                return Ok(true);
            }

            if advance_x.abs() > chunk.width {
                self.append_eol(state, chunk, two_last_chars, two_last_chars_pos)?;
                return Ok(true);
            }

            if advance_y <= text_orientation * chunk.not_a_space {
                reset_last_chars(two_last_chars, two_last_chars_pos);
            }

            if advance_y <= text_orientation * chunk.tracking_space_min {
                if should_add_whitespace(two_last_chars, *two_last_chars_pos) {
                    reset_last_chars(two_last_chars, two_last_chars_pos);
                    let prev = chunk.prev_transform.unwrap_or(current_trm);
                    let font_name = chunk.font_name.clone();
                    self.flush_chunk(chunk)?;
                    self.push_whitespace(0.0, advance_y.abs(), prev, font_name)?;
                } else {
                    chunk.height += advance_y;
                }
            } else if !self.add_fake_spaces(
                state,
                chunk,
                two_last_chars,
                two_last_chars_pos,
                advance_y,
                text_orientation,
            )? {
                if !chunk.has_content {
                    reset_last_chars(two_last_chars, two_last_chars_pos);
                    let prev = chunk.prev_transform.unwrap_or(current_trm);
                    let font_name = chunk.font_name.clone();
                    self.push_whitespace(0.0, advance_y.abs(), prev, font_name)?;
                } else {
                    chunk.height += advance_y;
                }
            }

            if advance_x.abs() > chunk.width * VERTICAL_SHIFT_RATIO {
                self.flush_chunk(chunk)?;
            }
            return Ok(true);
        }

        let advance_x = (pos_x - last_pos_x) / advance_scale;
        let advance_y = pos_y - last_pos_y;
        let raw_w = if chunk.width != 0.0 {
            chunk.width
        } else {
            chunk.total_width
        };
        let text_orientation = if raw_w > 0.0 {
            1.0
        } else if raw_w < 0.0 {
            -1.0
        } else {
            0.0
        };

        if advance_x < text_orientation * chunk.negative_space_max {
            if advance_y.abs() > 0.5 * chunk.height {
                self.append_eol(state, chunk, two_last_chars, two_last_chars_pos)?;
                return Ok(true);
            }
            if state.rendering_mode != 3 {
                reset_last_chars(two_last_chars, two_last_chars_pos);
            }
            self.flush_chunk(chunk)?;
            return Ok(true);
        }

        let text_rise_delta = state.text_rise - chunk.prev_text_rise;
        let advance_y_corrected = if text_rise_delta == 0.0 || state.font_size == 0.0 {
            advance_y
        } else {
            advance_y - (current_trm.d / state.font_size) * text_rise_delta
        };
        if advance_y_corrected.abs() > chunk.height {
            self.append_eol(state, chunk, two_last_chars, two_last_chars_pos)?;
            return Ok(true);
        }

        if advance_x <= text_orientation * chunk.not_a_space
            && (state.rendering_mode != 3
                || !should_add_whitespace(two_last_chars, *two_last_chars_pos))
        {
            reset_last_chars(two_last_chars, two_last_chars_pos);
        }

        if advance_x <= text_orientation * chunk.tracking_space_min {
            if should_add_whitespace(two_last_chars, *two_last_chars_pos) {
                reset_last_chars(two_last_chars, two_last_chars_pos);
                let prev = chunk.prev_transform.unwrap_or(current_trm);
                let font_name = chunk.font_name.clone();
                let ws_width = if self.options.include_char_metrics {
                    (advance_x * chunk.text_advance_scale).abs()
                } else {
                    advance_x.abs()
                };
                self.flush_chunk(chunk)?;
                self.push_whitespace(ws_width, 0.0, prev, font_name)?;
            } else {
                chunk.width += advance_x;
                if advance_x > 0.0 {
                    chunk.last_space_gap = Some((advance_x * chunk.text_advance_scale).abs());
                }
            }
        } else if !self.add_fake_spaces(
            state,
            chunk,
            two_last_chars,
            two_last_chars_pos,
            advance_x,
            text_orientation,
        )? {
            if !chunk.has_content {
                reset_last_chars(two_last_chars, two_last_chars_pos);
                let prev = chunk.prev_transform.unwrap_or(current_trm);
                let font_name = chunk.font_name.clone();
                let ws_width = if self.options.include_char_metrics {
                    (advance_x * chunk.text_advance_scale).abs()
                } else {
                    advance_x.abs()
                };
                self.push_whitespace(ws_width, 0.0, prev, font_name)?;
            } else {
                chunk.width += advance_x;
            }
        }

        if advance_y.abs() > chunk.height * VERTICAL_SHIFT_RATIO {
            self.flush_chunk(chunk)?;
        }
        Ok(true)
    }

    fn add_fake_spaces(
        &mut self,
        state: &TextState,
        chunk: &mut PendingChunk,
        two_last_chars: &mut [char; 2],
        two_last_chars_pos: &mut usize,
        width: f64,
        text_orientation: f64,
    ) -> Result<bool, Decline> {
        if text_orientation * chunk.space_in_flow_min <= width
            && width <= text_orientation * chunk.space_in_flow_max
        {
            let space_w = (width * chunk.text_advance_scale).abs();
            let non_uniform_space = self.options.include_char_metrics
                && !chunk.vertical
                && chunk.initialized
                && chunk.space_count > 0
                && chunk.height > 0.0
                && ((space_w - chunk.min_space_width).abs() > 0.04 * chunk.height
                    || (space_w - chunk.max_space_width).abs() > 0.04 * chunk.height);
            if !non_uniform_space {
                if chunk.initialized {
                    reset_last_chars(two_last_chars, two_last_chars_pos);
                    if let Some(intersector) = self.intersector.as_deref_mut() {
                        intersector.add_extra_char(" ");
                    } else {
                        chunk.str_buf.push_space();
                        chunk.record_space_width(space_w);
                    }
                    chunk.has_content = true;
                }
                return Ok(false);
            }
        }
        let font_name = chunk.font_name.clone();
        let (ws_width, ws_height) = if chunk.vertical {
            (0.0, width)
        } else if self.options.include_char_metrics {
            (width * chunk.text_advance_scale, 0.0)
        } else {
            (width, 0.0)
        };
        let trm = match chunk.prev_transform {
            Some(prev) => prev,
            None => state.current_text_transform()?,
        };
        self.flush_chunk(chunk)?;
        reset_last_chars(two_last_chars, two_last_chars_pos);
        self.push_whitespace(ws_width.abs(), ws_height.abs(), trm, font_name)?;
        Ok(true)
    }

    fn append_eol(
        &mut self,
        state: &TextState,
        chunk: &mut PendingChunk,
        two_last_chars: &mut [char; 2],
        two_last_chars_pos: &mut usize,
    ) -> Result<(), Decline> {
        if let Some(intersector) = self.intersector.as_deref_mut() {
            intersector.add_extra_char("\n");
        }
        reset_last_chars(two_last_chars, two_last_chars_pos);
        if chunk.initialized {
            chunk.has_eol = true;
            self.flush_chunk(chunk)?;
        } else if self.intersector.is_none() {
            let trm = state.current_text_transform()?;
            let font_name = state.font.as_ref().map(|f| f.style_name.clone());
            self.push_entry(PdfTextContentEntry::Item(PdfTextItem {
                str: String::new(),
                dir: "ltr".to_string(),
                transform: trm.as_array(),
                width: 0.0,
                height: 0.0,
                font_name,
                has_eol: true,
                actual_text: false,
                space_width: None,
            }))?;
        }
        Ok(())
    }

    fn push_whitespace(
        &mut self,
        width: f64,
        height: f64,
        transform: Matrix2D,
        font_name: Option<String>,
    ) -> Result<(), Decline> {
        if let Some(intersector) = self.intersector.as_deref_mut() {
            intersector.add_extra_char(" ");
            return Ok(());
        }
        self.push_entry(PdfTextContentEntry::Item(PdfTextItem {
            str: " ".to_string(),
            dir: "ltr".to_string(),
            transform: transform.as_array(),
            width: normalize_zero(width.abs()),
            height: normalize_zero(height.abs()),
            font_name,
            has_eol: false,
            actual_text: false,
            space_width: None,
        }))
    }

    fn flush_chunk(&mut self, chunk: &mut PendingChunk) -> Result<(), Decline> {
        if !chunk.initialized {
            return Ok(());
        }
        if !chunk.vertical {
            chunk.total_width += chunk.width * chunk.text_advance_scale;
        } else {
            chunk.total_height += chunk.height * chunk.text_advance_scale;
        }
        if self.intersector.is_some() {
            chunk.initialized = false;
            chunk.is_actual_text = false;
            chunk.has_eol = false;
            chunk.has_content = false;
            return Ok(());
        }
        let text = std::mem::take(&mut chunk.str_buf);
        let (final_str, dir) = run_bidi_transform(&text, chunk.is_actual_text, chunk.vertical);
        let space_width =
            if self.options.include_char_metrics && !chunk.vertical && chunk.space_count > 0 {
                let avg = chunk.space_width_sum / f64::from(chunk.space_count);
                (avg.is_finite() && avg > 0.0)
                    .then(|| normalize_zero((avg * 10_000.0).round() / 10_000.0))
            } else {
                None
            };
        let item = PdfTextItem {
            str: final_str,
            dir: dir.to_string(),
            transform: chunk.transform.as_array(),
            width: normalize_zero(chunk.total_width.abs()),
            height: normalize_zero(chunk.total_height.abs()),
            font_name: chunk.font_name.clone(),
            has_eol: chunk.has_eol,
            actual_text: chunk.is_actual_text,
            space_width,
        };
        chunk.initialized = false;
        chunk.is_actual_text = false;
        chunk.has_eol = false;
        chunk.has_content = false;
        chunk.reset_space_metrics();
        self.push_entry(PdfTextContentEntry::Item(item))
    }

    fn close_actual_text_frame(
        &mut self,
        frame: ActualTextFrame,
        chunk: &mut PendingChunk,
    ) -> Result<(), Decline> {
        self.flush_chunk(chunk)?;
        if !frame.saw_any_glyph && !frame.text.is_empty() {
            self.has_unsupported_actual_text = true;
        }
        Ok(())
    }
}

fn update_advance_scale(state: &TextState, chunk: &mut PendingChunk) {
    if !chunk.initialized {
        return;
    }
    let scale_line_x = state.text_line_matrix.a.hypot(state.text_line_matrix.b);
    let scale_ctm_x = state.ctm.a.hypot(state.ctm.b);
    let scale_factor = scale_ctm_x * scale_line_x;
    if scale_factor == chunk.text_advance_scale {
        return;
    }
    if !chunk.vertical {
        chunk.total_width += chunk.width * chunk.text_advance_scale;
        chunk.width = 0.0;
    } else {
        chunk.total_height += chunk.height * chunk.text_advance_scale;
        chunk.height = 0.0;
    }
    chunk.text_advance_scale = scale_factor;
}

fn apply_inverse_rotation(x: f64, y: f64, m: Matrix2D, vertical: bool) -> (f64, f64) {
    if vertical {
        let scale_y = m.c.hypot(m.d);
        if scale_y == 0.0 {
            return (x, y);
        }
        let x_sign = if m.a * m.d - m.b * m.c < 0.0 {
            -1.0
        } else {
            1.0
        };
        return (
            x_sign * (m.d * x - m.c * y) / scale_y,
            (m.c * x + m.d * y) / scale_y,
        );
    }
    let scale_x = m.a.hypot(m.b);
    if scale_x == 0.0 {
        return (x, y);
    }
    let y_sign = if m.a * m.d - m.b * m.c < 0.0 {
        -1.0
    } else {
        1.0
    };
    (
        (m.a * x + m.b * y) / scale_x,
        y_sign * (-m.b * x + m.a * y) / scale_x,
    )
}

fn save_last_char(two_last: &mut [char; 2], pos: &mut usize, ch: char) -> bool {
    let next_pos = (*pos + 1) % 2;
    let ret = two_last[*pos] != ' ' && two_last[next_pos] == ' ';
    two_last[*pos] = ch;
    *pos = next_pos;
    ret
}

fn should_add_whitespace(two_last: &[char; 2], pos: usize) -> bool {
    two_last[pos] != ' ' && two_last[(pos + 1) % 2] == ' '
}

fn reset_last_chars(two_last: &mut [char; 2], pos: &mut usize) {
    two_last[0] = ' ';
    two_last[1] = ' ';
    *pos = 0;
}

fn has_active_actual_text(
    parent: &Option<&mut ActualTextFrame>,
    stack: &[Option<ActualTextFrame>],
) -> bool {
    parent.is_some() || stack.iter().any(Option::is_some)
}

fn active_actual_text_mut<'a>(
    parent: &'a mut Option<&mut ActualTextFrame>,
    stack: &'a mut [Option<ActualTextFrame>],
) -> Option<&'a mut ActualTextFrame> {
    if let Some(p) = parent.as_deref_mut() {
        return Some(p);
    }
    // Outermost non-null frame wins, matching PDF.js `getActiveActualTextScope()`.
    stack.iter_mut().find_map(Option::as_mut)
}

fn resolve_marked_content_props<'a>(
    document: &'a Document,
    resources: &'a LoadedResources,
    props_arg: &'a Object,
) -> Result<Option<&'a Dictionary>, Decline> {
    let (_, resolved) =
        resolve_object(document, props_arg).ok_or(Decline::UnsupportedMarkedContent)?;
    match resolved {
        Object::Dictionary(dict) => Ok(Some(dict)),
        Object::Name(prop_name) => {
            let Some(raw_entry) = resources.properties.get(prop_name) else {
                return Ok(None);
            };
            let (_, entry) =
                resolve_object(document, raw_entry).ok_or(Decline::UnsupportedMarkedContent)?;
            match entry {
                Object::Dictionary(dict) => Ok(Some(dict)),
                Object::Null => Ok(None),
                _ => Err(Decline::UnsupportedMarkedContent),
            }
        }
        _ => Err(Decline::MalformedOperator),
    }
}

fn require_empty_operands(operands: &[Object]) -> Result<(), Decline> {
    if operands.is_empty() {
        Ok(())
    } else {
        Err(Decline::MalformedOperator)
    }
}

fn require_in_text(in_text: bool) -> Result<(), Decline> {
    if in_text {
        Ok(())
    } else {
        Err(Decline::InvalidNesting)
    }
}

fn single_number_operand(operands: &[Object]) -> Result<f64, Decline> {
    if operands.len() != 1 {
        return Err(Decline::MalformedOperator);
    }
    object_to_finite_f64(&operands[0]).ok_or(Decline::MalformedOperator)
}
