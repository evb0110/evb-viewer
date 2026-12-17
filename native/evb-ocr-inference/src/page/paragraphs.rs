// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccmain/paragraphs.cpp, src/ccmain/paragraphs_internal.h,
// src/ccstruct/ocrpara.cpp and related files listed in NOTICE
//   (C) Copyright 2011, Google Inc.
//   (C) Copyright 2010, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Paragraph detection: bit-exact port of Tesseract ccmain/paragraphs.cpp (+ paragraphs_internal.h,
//! ccstruct/ocrpara.cpp `ParagraphModel`, ocrblock.cpp `BLOCK::compute_row_margins`, polyblk.cpp
//! `PB_LINE_IT::get_line`).
//!
//! Usage (page layout side):
//! 1. At the end of Textord, [`compute_row_margins`] for every block (Tesseract calls it at the end of `TextordPage`):
//!    from the line box, the baseline at the line's left/right end, the x-height, the space and the first word's
//!    C_BLOB boxes it produces `lmargin`/`rmargin`/`has_drop_cap`.
//! 2. After recognition, [`detect_paragraphs_block`] for every block (`TessBaseAPI::DetectParagraphs(true)`,
//!    `paragraph_text_based = true` default): the lines that have words are given in reading order; for each
//!    line its words (WERD_RES order) with text, WERD box and per-character unicharset properties.
//!    Result: per-line paragraph index and the paragraphs (block `para_list` order).
//!
//! Model identity: an index into the model arena instead of C++'s pointer equality ([`ModelRef`]); `kCrownLeft` /
//! `kCrownRight` are separate values. Debug output was not ported.
#![allow(dead_code)]

use super::geom::{ICoord, Stats, TBox};

/// tesseract::ParagraphJustification
pub const JUSTIFICATION_UNKNOWN: i32 = 0;
pub const JUSTIFICATION_LEFT: i32 = 1;
pub const JUSTIFICATION_CENTER: i32 = 2;
pub const JUSTIFICATION_RIGHT: i32 = 3;

#[inline]
fn nearly_equal(x: i32, y: i32, tol: i32) -> bool {
    let d = x - y;
    d <= tol && -d <= tol
}

// ------------------------------------------------------------------ ParagraphModel (ocrpara)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ParagraphModel {
    pub justification: i32,
    pub margin: i32,
    pub first_indent: i32,
    pub body_indent: i32,
    pub tolerance: i32,
}

impl ParagraphModel {
    pub fn new(
        justification: i32,
        margin: i32,
        first_indent: i32,
        body_indent: i32,
        tolerance: i32,
    ) -> ParagraphModel {
        let added = first_indent.min(body_indent);
        ParagraphModel {
            justification,
            margin: margin + added,
            first_indent: first_indent - added,
            body_indent: body_indent - added,
            tolerance,
        }
    }
    pub fn valid_first_line(&self, lmargin: i32, lindent: i32, rindent: i32, rmargin: i32) -> bool {
        match self.justification {
            JUSTIFICATION_LEFT => nearly_equal(
                lmargin + lindent,
                self.margin + self.first_indent,
                self.tolerance,
            ),
            JUSTIFICATION_RIGHT => nearly_equal(
                rmargin + rindent,
                self.margin + self.first_indent,
                self.tolerance,
            ),
            JUSTIFICATION_CENTER => nearly_equal(lindent, rindent, self.tolerance * 2),
            _ => false,
        }
    }
    pub fn valid_body_line(&self, lmargin: i32, lindent: i32, rindent: i32, rmargin: i32) -> bool {
        match self.justification {
            JUSTIFICATION_LEFT => nearly_equal(
                lmargin + lindent,
                self.margin + self.body_indent,
                self.tolerance,
            ),
            JUSTIFICATION_RIGHT => nearly_equal(
                rmargin + rindent,
                self.margin + self.body_indent,
                self.tolerance,
            ),
            JUSTIFICATION_CENTER => nearly_equal(lindent, rindent, self.tolerance * 2),
            _ => false,
        }
    }
    pub fn is_flush(&self) -> bool {
        (self.justification == JUSTIFICATION_LEFT || self.justification == JUSTIFICATION_RIGHT)
            && (self.first_indent - self.body_indent).abs() <= self.tolerance
    }
    pub fn comparable(&self, o: &ParagraphModel) -> bool {
        if self.justification != o.justification {
            return false;
        }
        if self.justification == JUSTIFICATION_CENTER || self.justification == JUSTIFICATION_UNKNOWN
        {
            return true;
        }
        let tol = (self.tolerance + o.tolerance) / 4;
        nearly_equal(
            self.margin + self.first_indent,
            o.margin + o.first_indent,
            tol,
        ) && nearly_equal(
            self.margin + self.body_indent,
            o.margin + o.body_indent,
            tol,
        )
    }
}

// ------------------------------------------------------------------ RowInfo
/// tesseract::RowInfo
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowInfo {
    pub text: String,
    pub ltr: bool,
    pub has_leaders: bool,
    pub has_drop_cap: bool,
    pub pix_ldistance: i32,
    pub pix_rdistance: i32,
    pub pix_xheight: f32,
    pub average_interword_space: i32,
    pub num_words: i32,
    pub lword_box: TBox,
    pub rword_box: TBox,
    pub lword_text: String,
    pub rword_text: String,
    pub lword_indicates_list_item: bool,
    pub lword_likely_starts_idea: bool,
    pub lword_likely_ends_idea: bool,
    pub rword_indicates_list_item: bool,
    pub rword_likely_starts_idea: bool,
    pub rword_likely_ends_idea: bool,
}

/// unicharset properties of a unichar used in paragraph detection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParaChar {
    /// `UNICHAR::first_uni` (first code point of the unichar string)
    pub first_uni: i32,
    pub is_alpha: bool,
    pub is_digit: bool,
    pub is_punct: bool,
    pub is_upper: bool,
    /// UNICHARSET::Direction
    pub direction: i32,
    /// id outside the unicharset (ignored for AnyLtr/Rtl)
    pub illegal: bool,
}

/// Recognized word (WERD_RES): WERD box (Tesseract coordinates), best_choice text and characters.
#[derive(Clone, Debug, Default)]
pub struct ParaWord {
    pub bbox: TBox,
    pub text: String,
    pub chars: Vec<ParaChar>,
    /// W_REP_CHAR
    pub rep_char: bool,
}

/// A line with words in the block (ROW + WERD_RESes, page order).
#[derive(Clone, Debug, Default)]
pub struct ParaRow {
    /// ROW::lmargin() / rmargin() ([`compute_row_margins`])
    pub lmargin: i32,
    pub rmargin: i32,
    /// ROW::space()
    pub space: i32,
    pub xheight: f32,
    pub has_drop_cap: bool,
    pub words: Vec<ParaWord>,
}

/// Tesseract PARA (+ model)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParagraphOut {
    pub model: Option<ParagraphModel>,
    pub is_list_item: bool,
    pub is_very_first_or_continuation: bool,
    pub has_drop_cap: bool,
}

// ------------------------------------------------------------------ Text properties
fn is_latin_letter(ch: i32) -> bool {
    (ch >= 'a' as i32 && ch <= 'z' as i32) || (ch >= 'A' as i32 && ch <= 'Z' as i32)
}
fn is_digit_like(ch: i32) -> bool {
    ch == 'o' as i32 || ch == 'O' as i32 || ch == 'l' as i32 || ch == 'I' as i32
}
/// strchr(s, ch): also matches ch == 0 (the terminator)
fn cstrchr(s: &[u8], ch: i32) -> bool {
    ch == 0 || s.iter().any(|&c| c as i32 == ch)
}
fn is_opening_punct(ch: i32) -> bool {
    cstrchr(b"'\"({[", ch)
}
fn is_terminal_punct(ch: i32) -> bool {
    cstrchr(b":'\".?!]})", ch)
}

fn skip_chars(s: &[u8], mut p: usize, toskip: &[u8]) -> usize {
    while p < s.len() && toskip.contains(&s[p]) {
        p += 1;
    }
    p
}
fn skip_chars_f(s: &[u8], mut p: usize, f: fn(i32) -> bool) -> usize {
    // C++: `char` is signed; non-ASCII bytes are negative
    while p < s.len() && f(s[p] as i8 as i32) {
        p += 1;
    }
    p
}
fn skip_one(s: &[u8], p: usize, toskip: &[u8]) -> usize {
    if p < s.len() && toskip.contains(&s[p]) {
        p + 1
    } else {
        p
    }
}

fn likely_list_numeral(word: &str) -> bool {
    const ROMANS: &[u8] = b"ivxlmdIVXLMD";
    const DIGITS: &[u8] = b"012345789";
    const OPEN: &[u8] = b"[{(";
    const SEP: &[u8] = b":;-.,";
    const CLOSE: &[u8] = b"]})";
    let s = word.as_bytes();
    let mut num_segments = 0;
    let mut pos = 0usize;
    while pos < s.len() && num_segments < 3 {
        let numeral_start = skip_one(s, skip_one(s, pos, OPEN), OPEN);
        let mut numeral_end = skip_chars(s, numeral_start, ROMANS);
        if numeral_end == numeral_start {
            numeral_end = skip_chars(s, numeral_start, DIGITS);
            if numeral_end == numeral_start {
                numeral_end = skip_chars_f(s, numeral_start, is_latin_letter);
                if numeral_end - numeral_start != 1 {
                    break;
                }
            }
        }
        num_segments += 1;
        pos = skip_chars(s, skip_chars(s, numeral_end, CLOSE), SEP);
        if pos == numeral_end {
            break;
        }
    }
    pos == s.len()
}

fn likely_list_mark(word: &str) -> bool {
    let s = word.as_bytes();
    s.len() == 1 && b"0Oo*.,+.".contains(&s[0])
}

/// `AsciiLikelyListItem`
pub fn ascii_likely_list_item(word: &str) -> bool {
    likely_list_mark(word) || likely_list_numeral(word)
}

fn likely_list_mark_unicode(ch: i32) -> bool {
    if ch < 0x80 {
        // std::string single_ch += ch (truncated to char)
        let c = ch as u8;
        return b"0Oo*.,+.".contains(&c) && c != 0;
    }
    matches!(
        ch,
        0x00B0
            | 0x2022
            | 0x25E6
            | 0x00B7
            | 0x25A1
            | 0x25A0
            | 0x25AA
            | 0x2B1D
            | 0x25BA
            | 0x25CF
            | 0x25CB
    )
}

/// `UniLikelyListItem`
fn uni_likely_list_item(w: &[ParaChar]) -> bool {
    if w.len() == 1 && likely_list_mark_unicode(w[0].first_uni) {
        return true;
    }
    let n = w.len();
    let skip_punc = |mut p: usize| {
        while p < n && w[p].is_punct {
            p += 1;
        }
        p
    };
    let skip_digits = |mut p: usize| {
        while p < n && (w[p].is_digit || is_digit_like(w[p].first_uni)) {
            p += 1;
        }
        p
    };
    let skip_romans = |mut p: usize| {
        const ROMANS: &[u8] = b"ivxlmdIVXLMD";
        while p < n {
            let ch = w[p].first_uni;
            if ch >= 0xF0 || !cstrchr(ROMANS, ch) {
                break;
            }
            p += 1;
        }
        p
    };
    let skip_alpha = |mut p: usize| {
        while p < n && w[p].is_alpha {
            p += 1;
        }
        p
    };
    let mut num_segments = 0;
    let mut pos = 0usize;
    while pos < n && num_segments < 3 {
        let numeral_start = skip_punc(pos);
        if numeral_start > pos + 1 {
            break;
        }
        let mut numeral_end = skip_romans(numeral_start);
        if numeral_end == numeral_start {
            numeral_end = skip_digits(numeral_start);
            if numeral_end == numeral_start {
                numeral_end = skip_alpha(numeral_start);
                if numeral_end - numeral_start != 1 {
                    break;
                }
            }
        }
        num_segments += 1;
        pos = skip_punc(numeral_end);
        if pos == numeral_end {
            break;
        }
    }
    pos == n
}

/// `LeftWordAttributes` (the werd/unicharset path when `chars` is populated; otherwise the ASCII path). Returns: (is_list, starts, ends)
pub fn left_word_attributes(chars: Option<&[ParaChar]>, utf8: &str) -> (bool, bool, bool) {
    let (mut is_list, mut starts, mut ends) = (false, false, false);
    if utf8.is_empty() || chars.is_some_and(|c| c.is_empty()) {
        return (false, false, true);
    }
    if let Some(w) = chars {
        if uni_likely_list_item(w) {
            is_list = true;
            starts = true;
            ends = true;
        }
        if w[0].is_upper {
            starts = true;
        }
        if w[0].is_punct {
            starts = true;
            ends = true;
        }
    } else {
        if ascii_likely_list_item(utf8) {
            is_list = true;
            starts = true;
        }
        let c = utf8.as_bytes()[0] as i8 as i32;
        if is_opening_punct(c) {
            starts = true;
        }
        if is_terminal_punct(c) {
            ends = true;
        }
        if c >= 'A' as i32 && c <= 'Z' as i32 {
            starts = true;
        }
    }
    (is_list, starts, ends)
}

/// `RightWordAttributes`
pub fn right_word_attributes(chars: Option<&[ParaChar]>, utf8: &str) -> (bool, bool, bool) {
    let (mut is_list, mut starts, mut ends) = (false, false, false);
    if utf8.is_empty() || chars.is_some_and(|c| c.is_empty()) {
        return (false, false, true);
    }
    if let Some(w) = chars {
        if uni_likely_list_item(w) {
            is_list = true;
            starts = true;
        }
        if w[w.len() - 1].is_punct {
            ends = true;
        }
    } else {
        if ascii_likely_list_item(utf8) {
            is_list = true;
            starts = true;
        }
        let b = utf8.as_bytes();
        let c = b[b.len() - 1] as i8 as i32;
        if is_opening_punct(c) || is_terminal_punct(c) {
            ends = true;
        }
    }
    (is_list, starts, ends)
}

fn any_rtl(w: &ParaWord) -> bool {
    w.chars
        .iter()
        .any(|c| !c.illegal && (c.direction == 1 || c.direction == 13))
}
fn any_ltr(w: &ParaWord) -> bool {
    w.chars
        .iter()
        .any(|c| !c.illegal && (c.direction == 0 || c.direction == 5))
}

/// `InitializeRowInfo(after_recognition = true, ...)`
pub fn initialize_row_info(row: &ParaRow) -> RowInfo {
    let mut info = RowInfo {
        pix_ldistance: row.lmargin,
        pix_rdistance: row.rmargin,
        average_interword_space: if row.space > 0 {
            row.space
        } else {
            (row.xheight as i32).max(1)
        },
        pix_xheight: row.xheight,
        has_drop_cap: row.has_drop_cap,
        ltr: true,
        lword_box: TBox::NULL,
        rword_box: TBox::NULL,
        ..Default::default()
    };
    // GetUTF8Text(RIL_TEXTLINE): word texts (the trailing ASCII space is dropped); only emptiness matters
    let words: Vec<&ParaWord> = row.words.iter().filter(|w| !w.text.is_empty()).collect();
    let line: String = words
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = line.trim_end_matches(|c: char| c.is_ascii_whitespace());
    if !trimmed.is_empty() {
        let lspaces = info.pix_ldistance / info.average_interword_space;
        for _ in 0..lspaces {
            info.text.push(' ');
        }
        info.text.push_str(trimmed);
    }
    if info.text.is_empty() {
        return info;
    }
    let (mut ltr, mut rtl, mut num_leaders) = (0, 0, 0);
    for w in &words {
        ltr += any_ltr(w) as i32;
        rtl += any_rtl(w) as i32;
        if w.rep_char {
            num_leaders += 1;
        }
    }
    info.ltr = ltr >= rtl;
    info.has_leaders = num_leaders > 3;
    info.num_words = words.len() as i32;
    if let (Some(l), Some(r)) = (words.first(), words.last()) {
        info.lword_text = l.text.clone();
        info.rword_text = r.text.clone();
        info.lword_box = l.bbox;
        info.rword_box = r.bbox;
        let (a, b, c) = left_word_attributes(Some(&l.chars), &info.lword_text);
        info.lword_indicates_list_item = a;
        info.lword_likely_starts_idea = b;
        info.lword_likely_ends_idea = c;
        let (a, b, c) = right_word_attributes(Some(&r.chars), &info.rword_text);
        info.rword_indicates_list_item = a;
        info.rword_likely_starts_idea = b;
        info.rword_likely_ends_idea = c;
    }
    info
}

// ------------------------------------------------------------------ Hypotheses
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelRef {
    Null,
    CrownLeft,
    CrownRight,
    /// index into the model arena
    Strong(usize),
}
impl ModelRef {
    fn strong(self) -> bool {
        matches!(self, ModelRef::Strong(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineType {
    Start,
    Body,
    Unknown,
    Multiple,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hyp {
    ty: LineType,
    model: ModelRef,
}

fn push_back_new<T: PartialEq + Copy>(v: &mut Vec<T>, d: T) {
    if !v.contains(&d) {
        v.push(d);
    }
}

#[derive(Clone, Debug)]
struct Row<'a> {
    ri: &'a RowInfo,
    lmargin: i32,
    lindent: i32,
    rindent: i32,
    rmargin: i32,
    hyps: Vec<Hyp>,
}

impl<'a> Row<'a> {
    fn new(ri: &'a RowInfo) -> Row<'a> {
        Row {
            ri,
            lmargin: 0,
            lindent: ri.pix_ldistance,
            rmargin: 0,
            rindent: ri.pix_rdistance,
            hyps: Vec::new(),
        }
    }
    fn line_type(&self) -> LineType {
        if self.hyps.is_empty() {
            return LineType::Unknown;
        }
        let (mut s, mut b) = (false, false);
        for h in &self.hyps {
            match h.ty {
                LineType::Start => s = true,
                LineType::Body => b = true,
                _ => {}
            }
        }
        if s && b {
            LineType::Multiple
        } else if s {
            LineType::Start
        } else {
            LineType::Body
        }
    }
    fn line_type_for(&self, m: ModelRef) -> LineType {
        if self.hyps.is_empty() {
            return LineType::Unknown;
        }
        let (mut s, mut b) = (false, false);
        for h in &self.hyps {
            if h.model != m {
                continue;
            }
            match h.ty {
                LineType::Start => s = true,
                LineType::Body => b = true,
                _ => {}
            }
        }
        if s && b {
            LineType::Multiple
        } else if s {
            LineType::Start
        } else {
            LineType::Body
        }
    }
    fn set_start_line(&mut self) {
        let lt = self.line_type();
        if lt == LineType::Unknown || lt == LineType::Body {
            push_back_new(
                &mut self.hyps,
                Hyp {
                    ty: LineType::Start,
                    model: ModelRef::Null,
                },
            );
        }
    }
    fn set_body_line(&mut self) {
        let lt = self.line_type();
        if lt == LineType::Unknown || lt == LineType::Start {
            push_back_new(
                &mut self.hyps,
                Hyp {
                    ty: LineType::Body,
                    model: ModelRef::Null,
                },
            );
        }
    }
    fn add_start_line(&mut self, m: ModelRef) {
        push_back_new(
            &mut self.hyps,
            Hyp {
                ty: LineType::Start,
                model: m,
            },
        );
        if let Some(p) = self.hyps.iter().position(|h| {
            *h == Hyp {
                ty: LineType::Start,
                model: ModelRef::Null,
            }
        }) {
            self.hyps.remove(p);
        }
    }
    fn add_body_line(&mut self, m: ModelRef) {
        push_back_new(
            &mut self.hyps,
            Hyp {
                ty: LineType::Body,
                model: m,
            },
        );
        if let Some(p) = self.hyps.iter().position(|h| {
            *h == Hyp {
                ty: LineType::Body,
                model: ModelRef::Null,
            }
        }) {
            self.hyps.remove(p);
        }
    }
    fn set_unknown(&mut self) {
        self.hyps.clear();
    }
    fn start_hypotheses(&self, out: &mut Vec<ModelRef>) {
        for h in &self.hyps {
            if h.ty == LineType::Start && h.model.strong() {
                push_back_new(out, h.model);
            }
        }
    }
    fn strong_hypotheses(&self, out: &mut Vec<ModelRef>) {
        for h in &self.hyps {
            if h.model.strong() {
                push_back_new(out, h.model);
            }
        }
    }
    fn non_null_hypotheses(&self, out: &mut Vec<ModelRef>) {
        for h in &self.hyps {
            if h.model != ModelRef::Null {
                push_back_new(out, h.model);
            }
        }
    }
    fn unique_start_hypothesis(&self) -> ModelRef {
        if self.hyps.len() != 1 || self.hyps[0].ty != LineType::Start {
            return ModelRef::Null;
        }
        self.hyps[0].model
    }
    fn unique_body_hypothesis(&self) -> ModelRef {
        if self.hyps.len() != 1 || self.hyps[0].ty != LineType::Body {
            return ModelRef::Null;
        }
        self.hyps[0].model
    }
    fn offside_indent(&self, just: i32) -> i32 {
        match just {
            JUSTIFICATION_RIGHT => self.lindent,
            JUSTIFICATION_LEFT => self.rindent,
            _ => self.lindent.max(self.rindent),
        }
    }
    fn alignside_indent(&self, just: i32) -> i32 {
        match just {
            JUSTIFICATION_RIGHT => self.rindent,
            JUSTIFICATION_LEFT => self.lindent,
            _ => self.lindent.max(self.rindent),
        }
    }
}

/// ParagraphTheory: model arena + block model list (order matters).
struct Theory {
    arena: Vec<ParagraphModel>,
    models: Vec<usize>,
}

impl Theory {
    fn get(&self, m: ModelRef) -> &ParagraphModel {
        match m {
            ModelRef::Strong(i) => &self.arena[i],
            _ => panic!("weak model"),
        }
    }
    fn add_model(&mut self, model: ParagraphModel) -> ModelRef {
        for &m in &self.models {
            if self.arena[m].comparable(&model) {
                return ModelRef::Strong(m);
            }
        }
        self.arena.push(model);
        let id = self.arena.len() - 1;
        self.models.push(id);
        ModelRef::Strong(id)
    }
    fn discard_unused_models(&mut self, used: &[ModelRef]) {
        self.models.retain(|&m| used.contains(&ModelRef::Strong(m)));
    }
    fn non_centered_models(&self, out: &mut Vec<ModelRef>) {
        for &m in &self.models {
            if self.arena[m].justification != JUSTIFICATION_CENTER {
                push_back_new(out, ModelRef::Strong(m));
            }
        }
    }
}

fn epsilon(space_pix: i32) -> i32 {
    space_pix * 4 / 5
}

fn acceptable_row_args(min_num_rows: i32, rows_len: usize, row_start: i32, row_end: i32) -> bool {
    if row_start < 0 || row_end as usize > rows_len || row_start > row_end {
        return false;
    }
    row_end - row_start >= min_num_rows
}

fn valid_first_line(rows: &[Row], row: usize, th: &Theory, m: ModelRef) -> bool {
    m.strong() && {
        let r = &rows[row];
        th.get(m)
            .valid_first_line(r.lmargin, r.lindent, r.rindent, r.rmargin)
    }
}
fn valid_body_line(rows: &[Row], row: usize, th: &Theory, m: ModelRef) -> bool {
    m.strong() && {
        let r = &rows[row];
        th.get(m)
            .valid_body_line(r.lmargin, r.lindent, r.rindent, r.rmargin)
    }
}
fn crown_compatible(rows: &[Row], a: usize, b: usize, m: ModelRef) -> bool {
    let (ra, rb) = (&rows[a], &rows[b]);
    match m {
        ModelRef::CrownRight => nearly_equal(
            ra.rindent + ra.rmargin,
            rb.rindent + rb.rmargin,
            epsilon(ra.ri.average_interword_space),
        ),
        ModelRef::CrownLeft => nearly_equal(
            ra.lindent + ra.lmargin,
            rb.lindent + rb.lmargin,
            epsilon(ra.ri.average_interword_space),
        ),
        _ => false,
    }
}

// ------------------------------------------------------------------ Clustering
#[derive(Clone, Copy, Debug, Default)]
struct Cluster {
    center: i32,
    count: i32,
}

fn get_clusters(mut values: Vec<i32>, max_cluster_width: i32) -> Vec<Cluster> {
    values.sort();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < values.len() {
        let orig = i;
        let lo = values[i];
        let mut hi = lo;
        i += 1;
        while i < values.len() && values[i] <= lo + max_cluster_width {
            hi = values[i];
            i += 1;
        }
        out.push(Cluster {
            center: (hi + lo) / 2,
            count: (i - orig) as i32,
        });
    }
    out
}

fn closest_cluster(clusters: &[Cluster], value: i32) -> usize {
    let mut best = 0usize;
    for (i, c) in clusters.iter().enumerate() {
        if (value - c.center).abs() < (value - clusters[best].center).abs() {
            best = i;
        }
    }
    best
}

fn calculate_tab_stops(
    rows: &[Row],
    row_start: usize,
    row_end: usize,
    tolerance: i32,
) -> (Vec<Cluster>, Vec<Cluster>) {
    if !acceptable_row_args(1, rows.len(), row_start as i32, row_end as i32) {
        return (vec![], vec![]);
    }
    let il: Vec<i32> = (row_start..row_end).map(|i| rows[i].lindent).collect();
    let ir: Vec<i32> = (row_start..row_end).map(|i| rows[i].rindent).collect();
    let initial_left = get_clusters(il, tolerance);
    let initial_right = get_clusters(ir, tolerance);
    let mut infrequent = 0;
    if row_end - row_start >= 8 {
        infrequent = 1;
    }
    if row_end - row_start >= 20 {
        infrequent = 2;
    }
    let mut lefts = Vec::new();
    let mut rights = Vec::new();
    let keep = |i: usize| {
        let li = closest_cluster(&initial_left, rows[i].lindent);
        let ri = closest_cluster(&initial_right, rows[i].rindent);
        initial_left[li].count > infrequent || initial_right[ri].count > infrequent
    };
    for i in row_start..row_end {
        if keep(i) {
            lefts.push(rows[i].lindent);
            rights.push(rows[i].rindent);
        }
    }
    let mut left_tabs = get_clusters(lefts.clone(), tolerance);
    let mut right_tabs = get_clusters(rights.clone(), tolerance);
    if (left_tabs.len() == 1 && right_tabs.len() >= 4)
        || (right_tabs.len() == 1 && left_tabs.len() >= 4)
    {
        for i in row_start..row_end {
            if !keep(i) {
                lefts.push(rows[i].lindent);
                rights.push(rows[i].rindent);
            }
        }
    }
    left_tabs = get_clusters(lefts, tolerance);
    right_tabs = get_clusters(rights, tolerance);
    let prune = |tabs: &mut Vec<Cluster>| {
        let mut to_prune: i32 = -1;
        for i in (0..tabs.len()).rev() {
            if to_prune < 0 || tabs[i].count < tabs[to_prune as usize].count {
                to_prune = i as i32;
            }
        }
        if to_prune >= 0 && tabs[to_prune as usize].count <= infrequent {
            tabs.remove(to_prune as usize);
        }
    };
    if left_tabs.len() == 3 && right_tabs.len() >= 4 {
        prune(&mut left_tabs);
    }
    if right_tabs.len() == 3 && left_tabs.len() >= 4 {
        prune(&mut right_tabs);
    }
    (left_tabs, right_tabs)
}

fn first_word_would_have_fit_j(before: &Row, after: &Row, justification: i32) -> bool {
    if before.ri.num_words == 0 || after.ri.num_words == 0 {
        return true;
    }
    let mut available = if justification == JUSTIFICATION_CENTER {
        before.lindent + before.rindent
    } else {
        before.offside_indent(justification)
    };
    available -= before.ri.average_interword_space;
    if before.ri.ltr {
        after.ri.lword_box.width() < available
    } else {
        after.ri.rword_box.width() < available
    }
}

fn first_word_would_have_fit(before: &Row, after: &Row) -> bool {
    if before.ri.num_words == 0 || after.ri.num_words == 0 {
        return true;
    }
    let mut available = before.lindent;
    if before.rindent > available {
        available = before.rindent;
    }
    available -= before.ri.average_interword_space;
    if before.ri.ltr {
        after.ri.lword_box.width() < available
    } else {
        after.ri.rword_box.width() < available
    }
}

fn text_supports_break(before: &Row, after: &Row) -> bool {
    if before.ri.ltr {
        before.ri.rword_likely_ends_idea && after.ri.lword_likely_starts_idea
    } else {
        before.ri.lword_likely_ends_idea && after.ri.rword_likely_starts_idea
    }
}

fn likely_paragraph_start(before: &Row, after: &Row, j: i32) -> bool {
    before.ri.num_words == 0
        || (first_word_would_have_fit_j(before, after, j) && text_supports_break(before, after))
}

fn mark_rows_with_model(
    rows: &mut [Row],
    row_start: usize,
    row_end: usize,
    th: &Theory,
    model: ModelRef,
    eop_threshold: i32,
) {
    if !acceptable_row_args(0, rows.len(), row_start as i32, row_end as i32) {
        return;
    }
    let just = th.get(model).justification;
    for row in row_start..row_end {
        let vf = valid_first_line(rows, row, th, model);
        let vb = valid_body_line(rows, row, th, model);
        if vf && !vb {
            rows[row].add_start_line(model);
        } else if vb && !vf {
            rows[row].add_body_line(model);
        } else if vb && vf {
            let mut after_eop = row == row_start;
            if row > row_start {
                if eop_threshold > 0 {
                    after_eop = if just == JUSTIFICATION_LEFT {
                        rows[row - 1].rindent > eop_threshold
                    } else {
                        rows[row - 1].lindent > eop_threshold
                    };
                } else {
                    after_eop = first_word_would_have_fit_j(&rows[row - 1], &rows[row], just);
                }
            }
            if after_eop {
                rows[row].add_start_line(model);
            } else {
                rows[row].add_body_line(model);
            }
        }
    }
}

// ------------------------------------------------------------------ Geometric classification
struct GeoState {
    row_start: usize,
    row_end: usize,
    tolerance: i32,
    ltr: bool,
    left_tabs: Vec<Cluster>,
    right_tabs: Vec<Cluster>,
    just: i32,
    margin: i32,
    first_indent: i32,
    body_indent: i32,
    eop_threshold: i32,
}

impl GeoState {
    fn new(rows: &[Row], row_start: usize, row_end: usize) -> GeoState {
        let tolerance = interword_space(rows, row_start, row_end);
        let (left_tabs, right_tabs) = calculate_tab_stops(rows, row_start, row_end, tolerance);
        GeoState {
            row_start,
            row_end,
            tolerance,
            ltr: rows[row_start].ri.ltr,
            left_tabs,
            right_tabs,
            just: JUSTIFICATION_UNKNOWN,
            margin: 0,
            first_indent: 0,
            body_indent: 0,
            eop_threshold: 0,
        }
    }
    fn assume_left(&mut self, rows: &[Row]) {
        self.just = JUSTIFICATION_LEFT;
        self.margin = rows[self.row_start].lmargin;
    }
    fn assume_right(&mut self, rows: &[Row]) {
        self.just = JUSTIFICATION_RIGHT;
        self.margin = rows[self.row_start].rmargin;
    }
    fn align_tabs(&self) -> &Vec<Cluster> {
        if self.just == JUSTIFICATION_RIGHT {
            &self.right_tabs
        } else {
            &self.left_tabs
        }
    }
    fn offside_tabs(&self) -> &Vec<Cluster> {
        if self.just == JUSTIFICATION_RIGHT {
            &self.left_tabs
        } else {
            &self.right_tabs
        }
    }
    fn is_full_row(&self, rows: &[Row], i: usize) -> bool {
        closest_cluster(&self.left_tabs, rows[i].lindent) == 0
            && closest_cluster(&self.right_tabs, rows[i].rindent) == 0
    }
    fn alignside_tab_index(&self, rows: &[Row], i: usize) -> usize {
        closest_cluster(self.align_tabs(), rows[i].alignside_indent(self.just))
    }
    fn model(&self) -> ParagraphModel {
        ParagraphModel::new(
            self.just,
            self.margin,
            self.first_indent,
            self.body_indent,
            self.tolerance,
        )
    }
}

fn geometric_classify_three_tab(rows: &mut [Row], s: &mut GeoState, th: &mut Theory) {
    let num_rows = (s.row_end - s.row_start) as i32;
    let mut num_full_rows = 0;
    let mut last_row_full = 0;
    for i in s.row_start..s.row_end {
        if s.is_full_row(rows, i) {
            num_full_rows += 1;
            if i == s.row_end - 1 {
                last_row_full += 1;
            }
        }
    }
    if (num_full_rows as f64) < 0.7 * num_rows as f64 {
        return;
    }
    s.eop_threshold = 0;
    if s.ltr {
        s.assume_left(rows);
    } else {
        s.assume_right(rows);
    }
    if s.align_tabs().len() == 2 {
        s.first_indent = s.align_tabs()[1].center;
        s.body_indent = s.align_tabs()[0].center;
    } else if num_rows - 1 == num_full_rows - last_row_full {
        let model = if s.ltr {
            ModelRef::CrownLeft
        } else {
            ModelRef::CrownRight
        };
        rows[s.row_start].add_start_line(model);
        for r in rows.iter_mut().take(s.row_end).skip(s.row_start + 1) {
            r.add_body_line(model);
        }
        return;
    } else {
        s.first_indent = s.align_tabs()[0].center;
        s.body_indent = s.first_indent;
        s.eop_threshold = (s.offside_tabs()[0].center + s.offside_tabs()[1].center) / 2;
    }
    let model = th.add_model(s.model());
    mark_rows_with_model(rows, s.row_start, s.row_end, th, model, s.eop_threshold);
}

fn geometric_classify(rows: &mut [Row], row_start: usize, row_end: usize, th: &mut Theory) {
    if !acceptable_row_args(4, rows.len(), row_start as i32, row_end as i32) {
        return;
    }
    recompute_margins_and_clear_hypotheses(rows, row_start, row_end, 10);
    let mut s = GeoState::new(rows, row_start, row_end);
    if s.left_tabs.len() > 2 && s.right_tabs.len() > 2 {
        return;
    }
    if s.left_tabs.len() <= 1 && s.right_tabs.len() <= 1 {
        return;
    }
    if s.left_tabs.len() + s.right_tabs.len() == 3 {
        geometric_classify_three_tab(rows, &mut s, th);
        return;
    }
    if s.right_tabs.len() > 2 {
        s.assume_left(rows);
    } else if s.left_tabs.len() > 2 {
        s.assume_right(rows);
    } else if s.ltr {
        s.assume_left(rows);
    } else {
        s.assume_right(rows);
    }
    if s.align_tabs().len() == 2 {
        let mut firsts = [0i32; 2];
        firsts[s.alignside_tab_index(rows, s.row_start)] += 1;
        let mut jam_packed = true;
        for i in s.row_start + 1..s.row_end {
            if first_word_would_have_fit_j(&rows[i - 1], &rows[i], s.just) {
                firsts[s.alignside_tab_index(rows, i)] += 1;
                jam_packed = false;
            }
        }
        if jam_packed
            && first_word_would_have_fit_j(&rows[s.row_end - 1], &rows[s.row_end - 1], s.just)
        {
            firsts[1 - s.alignside_tab_index(rows, s.row_end - 1)] += 1;
        }
        let p0 = (100 * firsts[0]) / s.align_tabs()[0].count;
        let p1 = (100 * firsts[1]) / s.align_tabs()[1].count;
        if (p0 < 20 && 30 < p1) || p0 + 30 < p1 {
            s.first_indent = s.align_tabs()[1].center;
            s.body_indent = s.align_tabs()[0].center;
        } else if (p1 < 20 && 30 < p0) || p1 + 30 < p0 {
            s.first_indent = s.align_tabs()[0].center;
            s.body_indent = s.align_tabs()[1].center;
        } else {
            return;
        }
    } else {
        s.first_indent = s.align_tabs()[0].center;
        s.body_indent = s.first_indent;
    }
    let model = th.add_model(s.model());
    s.eop_threshold = (s.offside_tabs()[0].center + s.offside_tabs()[1].center) / 2;
    if s.align_tabs().len() == 2 {
        for i in s.row_start..s.row_end - 1 {
            if valid_first_line(rows, i + 1, th, model)
                && !nearly_equal(
                    s.offside_tabs()[0].center,
                    rows[i].offside_indent(s.just),
                    s.tolerance,
                )
            {
                s.eop_threshold = 0;
                break;
            }
        }
    } else {
        for i in s.row_start..s.row_end - 1 {
            if !first_word_would_have_fit_j(&rows[i], &rows[i + 1], s.just)
                && !nearly_equal(
                    s.offside_tabs()[0].center,
                    rows[i].offside_indent(s.just),
                    s.tolerance,
                )
            {
                s.eop_threshold = 0;
                break;
            }
        }
    }
    mark_rows_with_model(rows, row_start, row_end, th, model, s.eop_threshold);
}

// ------------------------------------------------------------------ Smearer
fn calculate_open_models(
    rows: &[Row],
    th: &Theory,
    open: &mut [Vec<ModelRef>],
    rs: usize,
    re: usize,
    mut row_start: usize,
    mut row_end: usize,
) {
    if row_start < rs {
        row_start = rs;
    }
    if row_end > re {
        row_end = re;
    }
    let first = if row_start > 0 {
        row_start - 1
    } else {
        row_start
    };
    // OpenModels(row) = open_models_[row - row_start_ + 1]; for row = rs - 1 the index is 0
    let idx = |row: usize| row + 1 - rs;
    for row in first..row_end {
        if rows[row].ri.num_words == 0 {
            open[idx(row + 1)] = Vec::new();
        } else {
            let mut opened = std::mem::take(&mut open[idx(row)]);
            rows[row].start_hypotheses(&mut opened);
            let mut still = Vec::new();
            for &m in &opened {
                if valid_first_line(rows, row, th, m) || valid_body_line(rows, row, th, m) {
                    push_back_new(&mut still, m);
                }
            }
            open[idx(row)] = opened;
            open[idx(row + 1)] = still;
        }
    }
}

fn smear(rows: &mut [Row], rs0: usize, re0: usize, th: &Theory) {
    let (rs, re) = if acceptable_row_args(0, rows.len(), rs0 as i32, re0 as i32) {
        (rs0, re0)
    } else {
        (0, 0)
    };
    let mut open: Vec<Vec<ModelRef>> = vec![Vec::new(); re - rs + 2];
    calculate_open_models(rows, th, &mut open, rs, re, rs, re);
    let idx = |row: usize| row + 1 - rs;
    for i in rs..re {
        if rows[i].ri.num_words == 0 {
            continue;
        }
        let (mut l_open, mut r_open) = (false, false);
        for &m in &open[idx(i)] {
            match th.get(m).justification {
                JUSTIFICATION_LEFT => l_open = true,
                JUSTIFICATION_RIGHT => r_open = true,
                _ => {
                    l_open = true;
                    r_open = true;
                }
            }
        }
        let likely_start = if i == 0 {
            true
        } else if (l_open && r_open) || (!l_open && !r_open) {
            likely_paragraph_start(&rows[i - 1], &rows[i], JUSTIFICATION_LEFT)
                || likely_paragraph_start(&rows[i - 1], &rows[i], JUSTIFICATION_RIGHT)
        } else if l_open {
            likely_paragraph_start(&rows[i - 1], &rows[i], JUSTIFICATION_LEFT)
        } else {
            likely_paragraph_start(&rows[i - 1], &rows[i], JUSTIFICATION_RIGHT)
        };
        if likely_start {
            let ms = open[idx(i)].clone();
            for m in ms {
                if valid_first_line(rows, i, th, m) {
                    rows[i].add_start_line(m);
                }
            }
        } else {
            let mut last = Vec::new();
            if i > 0 {
                rows[i - 1].strong_hypotheses(&mut last);
            } else {
                th.non_centered_models(&mut last);
            }
            for m in last {
                if valid_body_line(rows, i, th, m) {
                    rows[i].add_body_line(m);
                }
            }
        }
        let lt = rows[i].line_type();
        if lt == LineType::Unknown
            || (lt == LineType::Start && rows[i].unique_start_hypothesis() == ModelRef::Null)
        {
            let mut all = Vec::new();
            th.non_centered_models(&mut all);
            for m in all {
                if valid_first_line(rows, i, th, m) {
                    rows[i].add_start_line(m);
                }
            }
        }
        if rows[i].line_type() != LineType::Unknown {
            calculate_open_models(rows, th, &mut open, rs, re, i + 1, re);
        }
    }
}

// ------------------------------------------------------------------ Main algorithm
fn discard_unused_models(rows: &[Row], th: &mut Theory) {
    let mut used = Vec::new();
    for r in rows {
        r.strong_hypotheses(&mut used);
    }
    th.discard_unused_models(&used);
}

fn downgrade_weakest_to_crowns(th: &mut Theory, rows: &mut [Row]) {
    let mut end = rows.len() as i64;
    while end > 0 {
        let mut model = ModelRef::Null;
        while end > 0 {
            model = rows[(end - 1) as usize].unique_body_hypothesis();
            if model != ModelRef::Null {
                break;
            }
            end -= 1;
        }
        if end == 0 {
            break;
        }
        let mut start = end - 1;
        while start >= 0 && rows[start as usize].unique_body_hypothesis() == model {
            start -= 1;
        }
        if start >= 0
            && rows[start as usize].unique_start_hypothesis() == model
            && model.strong()
            && {
                let m = th.get(model);
                nearly_equal(m.first_indent, m.body_indent, m.tolerance)
            }
        {
            start -= 1;
        }
        start += 1;
        if model.strong() && th.get(model).justification == JUSTIFICATION_CENTER {
            end = start;
            continue;
        }
        if !model.strong() {
            while start > 0 && crown_compatible(rows, (start - 1) as usize, start as usize, model) {
                start -= 1;
            }
        }
        if start == 0
            || !model.strong()
            || (model.strong() && !valid_first_line(rows, (start - 1) as usize, th, model))
        {
            let mut crown = model;
            if model.strong() {
                crown = if th.get(model).justification == JUSTIFICATION_LEFT {
                    ModelRef::CrownLeft
                } else {
                    ModelRef::CrownRight
                };
            }
            rows[start as usize].set_unknown();
            rows[start as usize].add_start_line(crown);
            for row in (start + 1)..end {
                rows[row as usize].set_unknown();
                rows[row as usize].add_body_line(crown);
            }
        }
        end = start;
    }
    discard_unused_models(rows, th);
}

fn recompute_margins_and_clear_hypotheses(
    rows: &mut [Row],
    start: usize,
    end: usize,
    percentile: i32,
) {
    if !acceptable_row_args(0, rows.len(), start as i32, end as i32) {
        return;
    }
    let (mut lmin, mut lmax) = (
        rows[start].lmargin + rows[start].lindent,
        rows[start].lmargin + rows[start].lindent,
    );
    let (mut rmin, mut rmax) = (
        rows[start].rmargin + rows[start].rindent,
        rows[start].rmargin + rows[start].rindent,
    );
    for sr in rows.iter_mut().take(end).skip(start) {
        sr.set_unknown();
        if sr.ri.num_words == 0 {
            continue;
        }
        let l = sr.lmargin + sr.lindent;
        let r = sr.rmargin + sr.rindent;
        lmin = lmin.min(l);
        lmax = lmax.max(l);
        rmin = rmin.min(r);
        rmax = rmax.max(r);
    }
    let mut lefts = Stats::new(lmin, lmax);
    let mut rights = Stats::new(rmin, rmax);
    for sr in rows.iter().take(end).skip(start) {
        if sr.ri.num_words == 0 {
            continue;
        }
        lefts.add(sr.lmargin + sr.lindent, 1);
        rights.add(sr.rmargin + sr.rindent, 1);
    }
    let p = percentile.clamp(0, 100) as f64 / 100.0;
    let ignorable_left = lefts.ile(p) as i32;
    let ignorable_right = rights.ile(p) as i32;
    for sr in rows.iter_mut().take(end).skip(start) {
        let ld = ignorable_left - sr.lmargin;
        sr.lmargin += ld;
        sr.lindent -= ld;
        let rd = ignorable_right - sr.rmargin;
        sr.rmargin += rd;
        sr.rindent -= rd;
    }
}

fn interword_space(rows: &[Row], row_start: usize, row_end: usize) -> i32 {
    if row_end < row_start + 1 {
        return 1;
    }
    let word_height =
        (rows[row_start].ri.lword_box.height() + rows[row_end - 1].ri.lword_box.height()) / 2;
    let word_width =
        (rows[row_start].ri.lword_box.width() + rows[row_end - 1].ri.lword_box.width()) / 2;
    let mut sw = Stats::new(0, 4 + word_width);
    for r in rows.iter().take(row_end).skip(row_start) {
        if r.ri.num_words > 1 {
            sw.add(r.ri.average_interword_space, 1);
        }
    }
    let mut min_reasonable = word_height / 3;
    if min_reasonable < 2 {
        min_reasonable = 2;
    }
    let median = sw.median() as i32;
    if median > min_reasonable {
        median
    } else {
        min_reasonable
    }
}

/// InternalParagraphModelByOutline: (model, consistent)
fn internal_model_by_outline(
    rows: &[Row],
    start: usize,
    end: usize,
    tolerance: i32,
) -> (ParagraphModel, bool) {
    let mut ltr_count = 0;
    for r in rows.iter().take(end).skip(start) {
        ltr_count += r.ri.ltr as i32;
    }
    let ltr = ltr_count >= (end as i32 - start as i32) / 2;
    if !acceptable_row_args(2, rows.len(), start as i32, end as i32) {
        return (ParagraphModel::default(), true);
    }
    let lmargin = rows[start].lmargin;
    let rmargin = rows[start].rmargin;
    let (mut lmin, mut lmax) = (rows[start + 1].lindent, rows[start + 1].lindent);
    let (mut rmin, mut rmax) = (rows[start + 1].rindent, rows[start + 1].rindent);
    let (mut cmin, mut cmax) = (0, 0);
    for r in rows.iter().take(end).skip(start + 1) {
        if r.lmargin != lmargin || r.rmargin != rmargin {
            return (ParagraphModel::default(), false);
        }
        lmin = lmin.min(r.lindent);
        lmax = lmax.max(r.lindent);
        rmin = rmin.min(r.rindent);
        rmax = rmax.max(r.rindent);
        let c = r.rindent - r.lindent;
        cmin = cmin.min(c);
        cmax = cmax.max(c);
    }
    let (ldiff, rdiff, cdiff) = (lmax - lmin, rmax - rmin, cmax - cmin);
    if rdiff > tolerance && ldiff > tolerance {
        if cdiff < tolerance * 2 {
            if end - start < 3 {
                return (ParagraphModel::default(), true);
            }
            return (
                ParagraphModel::new(JUSTIFICATION_CENTER, 0, 0, 0, tolerance),
                true,
            );
        }
        return (ParagraphModel::default(), false);
    }
    if end - start < 3 {
        return (ParagraphModel::default(), true);
    }
    let body_left = ldiff < tolerance;
    let body_right = rdiff < tolerance;
    let left_model = ParagraphModel::new(
        JUSTIFICATION_LEFT,
        lmargin,
        rows[start].lindent,
        (lmin + lmax) / 2,
        tolerance,
    );
    let right_model = ParagraphModel::new(
        JUSTIFICATION_RIGHT,
        rmargin,
        rows[start].rindent,
        (rmin + rmax) / 2,
        tolerance,
    );
    let text_left = ltr || left_model.is_flush();
    let text_right = !ltr || right_model.is_flush();
    if tolerance < rdiff {
        if body_left && text_left {
            return (left_model, true);
        }
        return (ParagraphModel::default(), false);
    }
    if tolerance < ldiff {
        if body_right && text_right {
            return (right_model, true);
        }
        return (ParagraphModel::default(), false);
    }
    let first_left = rows[start].lindent;
    let first_right = rows[start].rindent;
    if ltr && body_left && (first_left < lmin || first_left > lmax) {
        return (left_model, true);
    }
    if !ltr && body_right && (first_right < rmin || first_right > rmax) {
        return (right_model, true);
    }
    (ParagraphModel::default(), false)
}

fn rows_fit_model(rows: &[Row], start: usize, end: usize, th: &Theory, m: ModelRef) -> bool {
    if !acceptable_row_args(1, rows.len(), start as i32, end as i32) {
        return false;
    }
    if !valid_first_line(rows, start, th, m) {
        return false;
    }
    (start + 1..end).all(|i| valid_body_line(rows, i, th, m))
}

fn mark_strong_evidence(rows: &mut [Row], row_start: usize, row_end: usize) {
    for i in row_start + 1..row_end {
        let tj = if rows[i - 1].ri.ltr {
            JUSTIFICATION_LEFT
        } else {
            JUSTIFICATION_RIGHT
        };
        if !rows[i].ri.rword_likely_starts_idea
            && !rows[i].ri.lword_likely_starts_idea
            && !first_word_would_have_fit_j(&rows[i - 1], &rows[i], tj)
        {
            rows[i].set_body_line();
        }
    }
    {
        let j = if rows[row_start].ri.ltr {
            JUSTIFICATION_LEFT
        } else {
            JUSTIFICATION_RIGHT
        };
        let (c, n) = (&rows[row_start], &rows[row_start + 1]);
        if c.line_type() == LineType::Unknown
            && !first_word_would_have_fit_j(c, n, j)
            && (c.ri.lword_likely_starts_idea || c.ri.rword_likely_starts_idea)
        {
            rows[row_start].set_start_line();
        }
    }
    for i in row_start + 1..row_end - 1 {
        let j = if rows[i].ri.ltr {
            JUSTIFICATION_LEFT
        } else {
            JUSTIFICATION_RIGHT
        };
        if rows[i].line_type() == LineType::Unknown
            && !first_word_would_have_fit_j(&rows[i], &rows[i + 1], j)
            && likely_paragraph_start(&rows[i - 1], &rows[i], j)
        {
            rows[i].set_start_line();
        }
    }
    {
        let i = row_end - 1;
        let j = if rows[i].ri.ltr {
            JUSTIFICATION_LEFT
        } else {
            JUSTIFICATION_RIGHT
        };
        if rows[i].line_type() == LineType::Unknown
            && !first_word_would_have_fit_j(&rows[i], &rows[i], j)
            && likely_paragraph_start(&rows[row_end - 2], &rows[i], j)
        {
            rows[i].set_start_line();
        }
    }
}

fn model_strong_evidence(
    rows: &mut [Row],
    row_start: usize,
    row_end: usize,
    allow_flush_models: bool,
    th: &mut Theory,
) {
    if !acceptable_row_args(2, rows.len(), row_start as i32, row_end as i32) {
        return;
    }
    let mut start = row_start;
    while start < row_end {
        while start < row_end && rows[start].line_type() != LineType::Start {
            start += 1;
        }
        if start + 1 >= row_end {
            break;
        }
        let tolerance = epsilon(rows[start + 1].ri.average_interword_space);
        let mut end = start;
        let mut last_model = ParagraphModel::default();
        loop {
            end += 1;
            let mut next_consistent;
            if end + 1 < row_end {
                let lt = rows[end].line_type();
                next_consistent = lt == LineType::Body
                    || (lt == LineType::Unknown
                        && !first_word_would_have_fit(&rows[end - 1], &rows[end]));
            } else {
                next_consistent = false;
            }
            if next_consistent {
                let (next_model, c) = internal_model_by_outline(rows, start, end + 1, tolerance);
                next_consistent = c;
                if (rows[start].ri.ltr
                    && last_model.justification == JUSTIFICATION_LEFT
                    && next_model.justification != JUSTIFICATION_LEFT)
                    || (!rows[start].ri.ltr
                        && last_model.justification == JUSTIFICATION_RIGHT
                        && next_model.justification != JUSTIFICATION_RIGHT)
                {
                    next_consistent = false;
                }
                last_model = next_model;
            } else {
                next_consistent = false;
            }
            if !(next_consistent && end < row_end) {
                break;
            }
        }
        if end > start + 1 {
            let mut model = ModelRef::Null;
            let tol = epsilon(interword_space(rows, start, end));
            let (new_model, _) = internal_model_by_outline(rows, start, end, tol);
            if new_model.justification == JUSTIFICATION_UNKNOWN {
            } else if new_model.is_flush() {
                if end == start + 2 {
                    end = start + 1;
                } else if start == row_start {
                    model = if new_model.justification == JUSTIFICATION_LEFT {
                        ModelRef::CrownLeft
                    } else {
                        ModelRef::CrownRight
                    };
                } else if allow_flush_models {
                    model = th.add_model(new_model);
                }
            } else {
                model = th.add_model(new_model);
            }
            if model != ModelRef::Null {
                rows[start].add_start_line(model);
                for r in rows.iter_mut().take(end).skip(start + 1) {
                    r.add_body_line(model);
                }
            }
        }
        start = end;
    }
}

fn strong_evidence_classify(rows: &mut [Row], row_start: usize, row_end: usize, th: &mut Theory) {
    if !acceptable_row_args(2, rows.len(), row_start as i32, row_end as i32) {
        return;
    }
    recompute_margins_and_clear_hypotheses(rows, row_start, row_end, 10);
    mark_strong_evidence(rows, row_start, row_end);
    model_strong_evidence(rows, row_start, row_end, false, th);
    smear(rows, row_start, row_end, th);
}

fn separate_simple_leader_lines(
    rows: &mut [Row],
    row_start: usize,
    row_end: usize,
    th: &mut Theory,
) {
    let mut i = row_start + 1;
    while i + 1 < row_end {
        if rows[i - 1].ri.has_leaders && rows[i].ri.has_leaders && rows[i + 1].ri.has_leaders {
            let m = th.add_model(ParagraphModel::new(JUSTIFICATION_UNKNOWN, 0, 0, 0, 0));
            rows[i].add_start_line(m);
        }
        i += 1;
    }
}

/// Paragraph (PARA) arena element
#[derive(Clone, Debug, Default)]
struct Para {
    model: Option<ModelRef>,
    is_list_item: bool,
    is_very_first_or_continuation: bool,
    has_drop_cap: bool,
}

fn convert_runs_to_paragraphs(
    rows: &mut [Row],
    owners: &mut [Option<usize>],
    paras: &mut Vec<Para>,
    th: &mut Theory,
) {
    let mut end = rows.len() as i64;
    while end > 0 {
        let mut start = end - 1;
        let mut model = ModelRef::Null;
        let mut single_line = false;
        let mut models = Vec::new();
        rows[start as usize].non_null_hypotheses(&mut models);
        if !models.is_empty() {
            model = models[0];
            if rows[start as usize].line_type_for(model) != LineType::Body {
                single_line = true;
            }
        }
        if model != ModelRef::Null && !single_line {
            loop {
                start -= 1;
                if !(start > 0 && rows[start as usize].line_type_for(model) == LineType::Body) {
                    break;
                }
            }
            if start < 0 || rows[start as usize].line_type_for(model) != LineType::Start {
                model = ModelRef::Null;
            }
        }
        if model == ModelRef::Null {
            end = start;
            continue;
        }
        let s = start as usize;
        let mut p = Para::default();
        if model == ModelRef::CrownLeft || model == ModelRef::CrownRight {
            p.is_very_first_or_continuation = true;
            for row in end as usize..rows.len() {
                if let Some(o) = owners[row] {
                    let om = paras[o].model.unwrap_or(ModelRef::Null);
                    if valid_body_line(rows, s, th, om)
                        && (s == 0 || valid_first_line(rows, s, th, om))
                    {
                        model = om;
                        break;
                    }
                }
            }
            if model == ModelRef::CrownLeft {
                model = th.add_model(ParagraphModel::new(
                    JUSTIFICATION_LEFT,
                    rows[s].lmargin + rows[s].lindent,
                    0,
                    0,
                    epsilon(rows[s].ri.average_interword_space),
                ));
            } else if model == ModelRef::CrownRight {
                // Tesseract'taki hali: rmargin + rmargin
                model = th.add_model(ParagraphModel::new(
                    JUSTIFICATION_RIGHT,
                    rows[s].rmargin + rows[s].rmargin,
                    0,
                    0,
                    epsilon(rows[s].ri.average_interword_space),
                ));
            }
        }
        rows[s].set_unknown();
        rows[s].add_start_line(model);
        for r in rows.iter_mut().take(end as usize).skip(s + 1) {
            r.set_unknown();
            r.add_body_line(model);
        }
        p.model = Some(model);
        p.has_drop_cap = rows[s].ri.has_drop_cap;
        p.is_list_item = if th.get(model).justification == JUSTIFICATION_RIGHT {
            rows[s].ri.rword_indicates_list_item
        } else {
            rows[s].ri.lword_indicates_list_item
        };
        paras.push(p);
        let pid = paras.len() - 1;
        for o in owners.iter_mut().take(end as usize).skip(s) {
            *o = Some(pid);
        }
        end = start;
    }
}

fn row_is_stranded(rows: &[Row], row: usize) -> bool {
    let mut row_models = Vec::new();
    rows[row].strong_hypotheses(&mut row_models);
    for &m in &row_models {
        // C++: `bool all_starts = rows[row].GetLineType();` (enum -> bool: always true)
        let mut all_starts = true;
        let mut run_length = 1;
        let mut i = row as i64 - 1;
        while i >= 0 {
            match rows[i as usize].line_type_for(m) {
                LineType::Start => run_length += 1,
                LineType::Multiple | LineType::Body => {
                    run_length += 1;
                    all_starts = false;
                }
                _ => break,
            }
            i -= 1;
        }
        for r in rows.iter().skip(row + 1) {
            match r.line_type_for(m) {
                LineType::Start => run_length += 1,
                LineType::Multiple | LineType::Body => {
                    run_length += 1;
                    all_starts = false;
                }
                _ => break,
            }
        }
        if run_length > 2 || (!all_starts && run_length > 1) {
            return false;
        }
    }
    true
}

fn leftover_segments(rows: &[Row], row_start: usize, row_end: usize) -> Vec<(usize, usize)> {
    let mut to_fix: Vec<(usize, usize)> = Vec::new();
    for i in row_start..row_end {
        let mut needs_fixing = false;
        let mut models = Vec::new();
        let mut models_w_crowns = Vec::new();
        rows[i].strong_hypotheses(&mut models);
        rows[i].non_null_hypotheses(&mut models_w_crowns);
        if models.is_empty() && !models_w_crowns.is_empty() {
            for r in rows.iter().skip(i + 1) {
                let mut em = Vec::new();
                let mut sem = Vec::new();
                r.non_null_hypotheses(&mut em);
                r.strong_hypotheses(&mut sem);
                if em.is_empty() {
                    needs_fixing = true;
                    break;
                } else if !sem.is_empty() {
                    needs_fixing = false;
                    break;
                }
            }
        } else if models.is_empty() && rows[i].ri.num_words > 0 {
            needs_fixing = true;
        }
        if !needs_fixing && !models.is_empty() {
            needs_fixing = row_is_stranded(rows, i);
        }
        if needs_fixing {
            match to_fix.last_mut() {
                Some(last) if last.1 as i64 == i as i64 - 1 => last.1 = i,
                _ => to_fix.push((i, i)),
            }
        }
    }
    to_fix.iter().map(|&(b, e)| (b, e + 1)).collect()
}

/// `DetectParagraphs(debug_level, row_infos, ...)`: per-line paragraph index and the paragraphs
/// (`CanonicalizeDetectionResults` order = block `para_list` order).
pub fn detect_paragraphs(row_infos: &[RowInfo]) -> (Vec<usize>, Vec<ParagraphOut>) {
    let mut th = Theory {
        arena: Vec::new(),
        models: Vec::new(),
    };
    let n = row_infos.len();
    let mut owners: Vec<Option<usize>> = vec![None; n];
    let mut rows: Vec<Row> = row_infos.iter().map(Row::new).collect();
    let mut paras: Vec<Para> = Vec::new();
    separate_simple_leader_lines(&mut rows, 0, n, &mut th);
    let leftovers = leftover_segments(&rows, 0, n);
    for &(b, e) in &leftovers {
        strong_evidence_classify(&mut rows, b, e, &mut th);
        let l2 = leftover_segments(&rows, b, e);
        let useful = l2.len() > 1 || (l2.len() == 1 && (l2[0].0 != 0 || l2[0].1 != n));
        if useful {
            for &(b2, e2) in &l2 {
                strong_evidence_classify(&mut rows, b2, e2, &mut th);
            }
        }
    }
    for &(b, e) in &leftover_segments(&rows, 0, n) {
        geometric_classify(&mut rows, b, e, &mut th);
    }
    downgrade_weakest_to_crowns(&mut th, &mut rows);
    for &(b, e) in &leftover_segments(&rows, 0, n) {
        for r in rows.iter_mut().take(e).skip(b) {
            r.set_unknown();
        }
    }
    convert_runs_to_paragraphs(&mut rows, &mut owners, &mut paras, &mut th);
    canonicalize(&owners, &paras, &th)
}

/// `CanonicalizeDetectionResults`: consecutive ownerless lines go to a shared empty PARA.
fn canonicalize(
    owners: &[Option<usize>],
    paras: &[Para],
    th: &Theory,
) -> (Vec<usize>, Vec<ParagraphOut>) {
    let mut out: Vec<ParagraphOut> = Vec::new();
    let mut row_para = Vec::with_capacity(owners.len());
    // source paragraph id (Some(pid)) or an empty paragraph (None + ordinal) -> output index
    let mut prev: Option<(Option<usize>, usize)> = None;
    for (i, o) in owners.iter().enumerate() {
        match o {
            None => {
                if i > 0 && matches!(prev, Some((None, _))) {
                    row_para.push(prev.unwrap().1);
                    continue;
                }
                out.push(ParagraphOut::default());
                let idx = out.len() - 1;
                prev = Some((None, idx));
                row_para.push(idx);
            }
            Some(p) => {
                if let Some((Some(pp), idx)) = prev
                    && pp == *p
                {
                    row_para.push(idx);
                    continue;
                }
                let pa = &paras[*p];
                out.push(ParagraphOut {
                    model: pa.model.map(|m| *th.get(m)),
                    is_list_item: pa.is_list_item,
                    is_very_first_or_continuation: pa.is_very_first_or_continuation,
                    has_drop_cap: pa.has_drop_cap,
                });
                let idx = out.len() - 1;
                prev = Some((Some(*p), idx));
                row_para.push(idx);
            }
        }
    }
    (row_para, out)
}

/// `DetectParagraphs(debug_level, after_text_recognition = true, block_start, models)`: the lines of a block
/// that have words (reading order). `is_image_block`: the block polygon is not text.
pub fn detect_paragraphs_block(
    rows: &[ParaRow],
    is_image_block: bool,
) -> (Vec<usize>, Vec<ParagraphOut>) {
    if rows.is_empty() {
        return (vec![], vec![]);
    }
    let mut infos: Vec<RowInfo> = rows.iter().map(initialize_row_info).collect();
    let min_l = infos.iter().map(|r| r.pix_ldistance).min().unwrap_or(0);
    let min_r = infos.iter().map(|r| r.pix_rdistance).min().unwrap_or(0);
    // C++: the min starting from the first line; both are subtracted only if one of them is > 0
    if min_l > 0 || min_r > 0 {
        for ri in &mut infos {
            ri.pix_ldistance -= min_l;
            ri.pix_rdistance -= min_r;
        }
    }
    if !is_image_block {
        detect_paragraphs(&infos)
    } else {
        canonicalize(
            &vec![None; infos.len()],
            &[],
            &Theory {
                arena: vec![],
                models: vec![],
            },
        )
    }
}

// ------------------------------------------------------------------ Row margins
/// `PB_LINE_IT::get_line`: intersection intervals of the y scanline with the polygon (start x, length).
pub fn poly_line_segments(pts: &[ICoord], y: i32) -> Vec<(i32, i32)> {
    let y = y as i16 as i32;
    let fy = y as f32 + 0.5f32;
    let n = pts.len();
    let mut xs: Vec<i32> = Vec::new();
    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let cur = pts[i];
        if (prev.y > y && cur.y <= y) || (prev.y <= y && cur.y > y) {
            let fx = 0.5f32
                + prev.x as f32
                + (cur.x - prev.x) as f32 * (fy - prev.y as f32) / (cur.y - prev.y) as f32;
            xs.push(fx as i16 as i32);
        }
    }
    xs.sort();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < xs.len() {
        out.push((xs[i], xs[i + 1] - xs[i]));
        i += 2;
    }
    // odd number of intersections: the last element data_relative(1) = the first element (cyclic)
    if xs.len() % 2 == 1 {
        let last = xs[xs.len() - 1];
        out.push((last, xs[0] - last));
    }
    out
}

fn left_margin(segs: &[(i32, i32)], x: i32) -> i32 {
    let mut found = false;
    let mut m = 0;
    for &(sx, _) in segs {
        let cur = x - sx;
        if cur >= 0 {
            if !found || cur < m {
                m = cur;
            }
            found = true;
        }
    }
    m
}

fn right_margin(segs: &[(i32, i32)], x: i32) -> i32 {
    let mut found = false;
    let mut m = 0;
    for &(sx, len) in segs {
        let cur = sx + len - x;
        if cur >= 0 {
            if !found || cur < m {
                m = cur;
            }
            found = true;
        }
    }
    m
}

/// `compute_row_margins` input (block row, page order)
#[derive(Clone, Debug, Default)]
pub struct MarginRow {
    /// ROW::bounding_box()
    pub bbox: TBox,
    /// ROW::base_line(bbox.left()) and base_line(bbox.right())
    pub base_at_left: f32,
    pub base_at_right: f32,
    pub xheight: f32,
    /// ROW::space()
    pub space: i32,
    /// C_BLOB boxes of the first word (needed only for the first line)
    pub first_word_blobs: Vec<TBox>,
}

/// `BLOCK::compute_row_margins`: per line (lmargin, rmargin, has_drop_cap). `poly`: block polygon
/// (None = block box, with `POLY_BLOCK(TBOX)` corner order). For a block with 0 or 1 lines Tesseract does not compute it:
/// it returns (0, 0, false).
pub fn compute_row_margins(
    block_box: TBox,
    poly: Option<&[ICoord]>,
    rows: &[MarginRow],
) -> Vec<(i32, i32, bool)> {
    let mut out = vec![(0, 0, false); rows.len()];
    if rows.len() <= 1 {
        return out;
    }
    let rect = [
        ICoord::new(block_box.l, block_box.t),
        ICoord::new(block_box.l, block_box.b),
        ICoord::new(block_box.r, block_box.b),
        ICoord::new(block_box.r, block_box.t),
    ];
    let pts: &[ICoord] = poly.unwrap_or(&rect);
    let first = &rows[0];
    let second = &rows[1];
    let mut drop_cap_bottom = first.bbox.t + first.bbox.height();
    let mut drop_cap_right = first.bbox.l;
    let mid_second_line = second.bbox.t - second.bbox.height() / 2;
    for b in &first.first_word_blobs {
        if b.b <= mid_second_line {
            out[0].2 = true;
            if drop_cap_bottom > b.b {
                drop_cap_bottom = b.b;
            }
            if drop_cap_right < b.r {
                drop_cap_right = b.r;
            }
        }
    }
    for (i, r) in rows.iter().enumerate() {
        let left_y = (r.base_at_left + r.xheight) as i32;
        let mut lm = left_margin(&poly_line_segments(pts, left_y), r.bbox.l);
        if r.bbox.t >= drop_cap_bottom {
            let mut d = r.bbox.l - r.space - drop_cap_right;
            if d < 0 {
                d = 0;
            }
            if d < lm {
                lm = d;
            }
        }
        let right_y = (r.base_at_right + r.xheight) as i32;
        let rm = right_margin(&poly_line_segments(pts, right_y), r.bbox.r);
        out[i].0 = lm;
        out[i].1 = rm;
    }
    out
}
