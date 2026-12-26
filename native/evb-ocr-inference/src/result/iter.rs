// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccmain/pageiterator.cpp, src/ccmain/ltrresultiterator.cpp,
// src/ccmain/resultiterator.cpp
//   (C) Copyright 2010, Google Inc.
//   (C) Copyright 2011, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Result iterator: bit-exact port of the behaviour of Tesseract `PageIterator` / `LTRResultIterator`
//! / `ResultIterator` (pageiterator.cpp, ltrresultiterator.cpp, resultiterator.cpp),
//! on [`Page`].
//!
//! - [`ResultIter::new`] = `TessBaseAPI::GetIterator()` (reading order; in RTL paragraphs words
//!   run right to left, short directional runs with LRM/RLM marks — `CalculateTextlineOrder`,
//!   `CalculateBlobOrder`, `AppendSuffixMarks`).
//! - [`ResultIter::new_ltr`] = `GetLTRIterator()` (strictly left to right; box/lstmbox/wordstrbox).
//!
//! Position model: the positions Tesseract `PAGE_RES_IT` visits (every word + line-less blocks)
//! are flattened into an array; the "previous" position is always the preceding array element (in
//! Tesseract the difference between `forward()` and `forward_with_empties()` shows only in empty
//! blocks and does not change the outcome of the comparisons the iterator uses).
//!
//! Tesseract quirks are deliberately preserved (e.g. `GetUTF8Text(RIL_SYMBOL)` appends the mark at
//! the start of a short run and immediately overwrites it; `CalculateTextlineOrder` in an RTL
//! paragraph pulls neutral words at the end of the line into the LTR run).
//!
//! EVB departs from Tesseract for Arabic-Indic numbers. Beside letters, Tesseract
//! reverses their digits, or leaves the whole word in page order; here the digits read left to
//! right and the word right to left, as in the Unicode bidirectional algorithm. Like European
//! digits, a number on its own has no strong direction when choosing paragraph order.
// The structure of the C/C++ source (indexed loops, do-while conditions) is deliberately preserved.
#![allow(
    clippy::needless_range_loop,
    clippy::nonminimal_bool,
    clippy::type_complexity
)]
use super::*;
use std::sync::Arc;

/// Tesseract `PageIteratorLevel` (RIL_BLOCK..RIL_SYMBOL).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Block = 0,
    Para = 1,
    TextLine = 2,
    Word = 3,
    Symbol = 4,
}

impl Level {
    fn up(self) -> Level {
        match self {
            Level::Symbol => Level::Word,
            Level::Word => Level::TextLine,
            Level::TextLine => Level::Para,
            _ => Level::Block,
        }
    }
}

/// Tesseract `StrongScriptDirection` (word direction).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrongDirection {
    Neutral = 0,
    LeftToRight = 1,
    RightToLeft = 2,
    Mix = 3,
}

/// `ParagraphInfo` result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParagraphInfo {
    pub justification: Justification,
    pub is_list_item: bool,
    pub is_crown: bool,
    pub first_line_indent: i32,
}

/// `WordFontAttributes` result (no font name in LSTM; `pointsize` from the line height).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordFont<'a> {
    /// legacy font name (LSTM: None)
    pub name: Option<&'a str>,
    pub bold: bool,
    pub italic: bool,
    pub underlined: bool,
    pub monospace: bool,
    pub serif: bool,
    pub smallcaps: bool,
    pub pointsize: i32,
    /// -1 if there is no font
    pub font_id: i32,
}

const K_MINOR_RUN_START: i32 = -1;
const K_MINOR_RUN_END: i32 = -2;
const K_COMPLEX_WORD: i32 = -3;
const LRM: &str = "\u{200E}";
const RLM: &str = "\u{200F}";

// UNICHARSET::Direction values
const U_LTR: u8 = 0;
const U_RTL: u8 = 1;
const U_EURO_NUM: u8 = 2;
const U_EURO_NUM_SEP: u8 = 3;
const U_EURO_NUM_TERM: u8 = 4;
const U_ARABIC_NUM: u8 = 5;
const U_COMMON_NUM_SEP: u8 = 6;
const U_OTHER_NEUTRAL: u8 = 10;
const U_RTL_ARABIC: u8 = 13;

/// Approximate ICU bidi class of a code point (fallback when the unicharset direction is absent).
/// In training Tesseract records `u_charDirection(first code point)`; this table covers common scripts.
pub fn unicode_direction(s: &str) -> u8 {
    let Some(c) = s.chars().next() else {
        return U_OTHER_NEUTRAL;
    };
    let u = c as u32;
    match u {
        0x30..=0x39
        | 0xB2
        | 0xB3
        | 0xB9
        | 0x6F0..=0x6F9
        | 0x2070..=0x2079
        | 0x2080..=0x2089
        | 0xFF10..=0xFF19 => U_EURO_NUM,
        0x2B | 0x2D | 0x207A | 0x207B | 0x208A | 0x208B | 0x2212 | 0xFB29 | 0xFE62 | 0xFE63
        | 0xFF0B | 0xFF0D => U_EURO_NUM_SEP,
        0x23..=0x25
        | 0xA2..=0xA5
        | 0xB0
        | 0xB1
        | 0x2030..=0x2034
        | 0x20A0..=0x20CF
        | 0x2103
        | 0x2109
        | 0x212E
        | 0x2213
        | 0xFE5F
        | 0xFE69
        | 0xFE6A
        | 0xFF03..=0xFF05
        | 0xFFE0
        | 0xFFE1
        | 0xFFE5
        | 0xFFE6 => U_EURO_NUM_TERM,
        0x660..=0x669 | 0x66B | 0x66C | 0x600..=0x605 | 0x6DD => U_ARABIC_NUM,
        0x2C | 0x2E | 0x2F | 0x3A | 0xA0 | 0x60C | 0x202F | 0x2044 | 0xFE50 | 0xFE52 | 0xFE55
        | 0xFF0C | 0xFF0E | 0xFF0F | 0xFF1A => U_COMMON_NUM_SEP,
        0x9 | 0xB | 0x1F => 8,
        0xA | 0xD | 0x1C..=0x1E | 0x85 | 0x2029 => 7,
        0x20 | 0xC | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x205F | 0x3000 => 9,
        0x300..=0x36F
        | 0x483..=0x489
        | 0x591..=0x5BD
        | 0x5BF
        | 0x5C1
        | 0x5C2
        | 0x5C4
        | 0x5C5
        | 0x5C7
        | 0x610..=0x61A
        | 0x64B..=0x65F
        | 0x670
        | 0x6D6..=0x6DC
        | 0x6DF..=0x6E4
        | 0x6E7
        | 0x6E8
        | 0x6EA..=0x6ED
        | 0x200B
        | 0x200C
        | 0x200D
        | 0x711
        | 0x730..=0x74A
        | 0x7A6..=0x7B0
        | 0x7EB..=0x7F3 => 17,
        // direction formatting characters: LRE, LRO, RLE, RLO, PDF, FSI, LRI, RLI, PDI
        0x202A => 11,
        0x202D => 12,
        0x202B => 14,
        0x202E => 15,
        0x202C => 16,
        0x2068 => 19,
        0x2066 => 20,
        0x2067 => 21,
        0x2069 => 22,
        0x5BE
        | 0x5C0
        | 0x5C3
        | 0x5C6
        | 0x5D0..=0x5FF
        | 0x7C0..=0x7FF
        | 0x800..=0x85F
        | 0xFB1D..=0xFB4F
        | 0x10800..=0x10FFF
        | 0x1E800..=0x1EDFF
        | 0x200F => U_RTL,
        0x608
        | 0x60B
        | 0x60D
        | 0x61B..=0x64A
        | 0x66D..=0x66F
        | 0x671..=0x6D5
        | 0x6E5
        | 0x6E6
        | 0x6EE
        | 0x6EF
        | 0x6FA..=0x6FF
        | 0x700..=0x7BF
        | 0x860..=0x8FF
        | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF
        | 0x1EE00..=0x1EEFF => U_RTL_ARABIC,
        0x21
        | 0x22
        | 0x26..=0x2A
        | 0x3B..=0x40
        | 0x5B..=0x60
        | 0x7B..=0x7E
        | 0xA1
        | 0xA6..=0xA9
        | 0xAB
        | 0xAC
        | 0xAE
        | 0xAF
        | 0xB4
        | 0xB6..=0xB8
        | 0xBB..=0xBF
        | 0xD7
        | 0xF7
        | 0x2010..=0x2027
        | 0x2035..=0x2043
        | 0x2045..=0x205E
        | 0x2190..=0x2211
        | 0x2214..=0x2335
        | 0x2500..=0x27FF
        | 0x3001..=0x3004
        | 0x3008..=0x3020
        | 0xFE10..=0xFE19
        | 0xFE30..=0xFE4F
        | 0xFF01
        | 0xFF02
        | 0xFF06..=0xFF0A
        | 0xFF1B..=0xFF20
        | 0xFF3B..=0xFF40
        | 0xFF5B..=0xFF65 => U_OTHER_NEUTRAL,
        0x200E => U_LTR,
        _ => U_LTR,
    }
}

/// Symbol direction: the unicharset value if given, otherwise the fallback. A space (" ") is always unichar 0 in Tesseract
/// and is loaded in all LSTM unicharsets from the "NULL 0 Common 0" line (no direction field): its direction defaults to
/// `U_LEFT_TO_RIGHT`, not ICU's WS class. Therefore a space inside a word (e.g. at the end of an RTL line
/// the word "ونسى ") makes the word DIR_MIX and Tesseract appends RLM.
fn sym_dir(s: &SymbolResult) -> u8 {
    s.direction.unwrap_or_else(|| {
        if s.text == " " {
            U_LTR
        } else {
            unicode_direction(&s.text)
        }
    })
}

/// Only strong characters count when choosing the paragraph direction.
fn paragraph_vote(w: &WordResult) -> StrongDirection {
    let mut rtl = false;
    let mut ltr = false;
    for s in &w.symbols {
        let d = sym_dir(s);
        rtl |= d == U_RTL || d == U_RTL_ARABIC;
        ltr |= d == U_LTR;
    }
    match (ltr, rtl) {
        (false, true) => StrongDirection::RightToLeft,
        (true, false) => StrongDirection::LeftToRight,
        (false, false) => StrongDirection::Neutral,
        _ => StrongDirection::Mix,
    }
}

/// A standalone Arabic-Indic number reads left to right, including its
/// delimiters. A number attached to an RTL word follows the word's runs.
pub fn word_direction(w: &WordResult) -> StrongDirection {
    let vote = paragraph_vote(w);
    if vote == StrongDirection::Neutral && w.symbols.iter().any(|s| sym_dir(s) == U_ARABIC_NUM) {
        StrongDirection::LeftToRight
    } else {
        vote
    }
}

/// `ResultIterator::CurrentParagraphIsLtr` (for a single paragraph).
pub fn paragraph_is_ltr(p: &Paragraph) -> bool {
    let mut lines = p.lines.iter().filter(|l| !l.words.is_empty());
    let Some(first) = lines.next() else {
        return true;
    };
    if paragraph_vote(&first.words[0]) == StrongDirection::RightToLeft {
        return false;
    }
    if paragraph_vote(first.words.last().unwrap()) == StrongDirection::LeftToRight {
        return true;
    }
    let mut balance = 0;
    for word in first.words.iter().chain(lines.flat_map(|l| &l.words)) {
        match paragraph_vote(word) {
            StrongDirection::LeftToRight => balance += 1,
            StrongDirection::RightToLeft => balance -= 1,
            StrongDirection::Neutral | StrongDirection::Mix => {}
        }
    }
    balance >= 0
}

/// `ResultIterator::CalculateTextlineOrder(paragraph_is_ltr, word_dirs, reading_order)`:
/// Reading order from the word directions in LTR order (negatives: run start/end/mixed word marks).
pub fn calculate_textline_order(paragraph_is_ltr: bool, word_dirs: &[StrongDirection]) -> Vec<i32> {
    use StrongDirection::*;
    let mut out = Vec::new();
    if word_dirs.is_empty() {
        return out;
    }
    let n = word_dirs.len() as i32;
    let (mut start, end, major_step, major, minor);
    if paragraph_is_ltr {
        start = 0;
        end = n;
        major_step = 1;
        major = LeftToRight;
        minor = RightToLeft;
    } else {
        start = n - 1;
        end = -1;
        major_step = -1;
        major = RightToLeft;
        minor = LeftToRight;
        // Special rule: if neutral words at the right end of the line are adjacent to an LTR word in the middle,
        // the end of the line is counted as a single LTR sequence.
        if word_dirs[start as usize] == Neutral {
            let mut neutral_end = start;
            while neutral_end > 0 && word_dirs[neutral_end as usize] == Neutral {
                neutral_end -= 1;
            }
            if neutral_end >= 0 && word_dirs[neutral_end as usize] == LeftToRight {
                let mut left = neutral_end;
                let mut i = left;
                while i >= 0 && word_dirs[i as usize] != RightToLeft {
                    if word_dirs[i as usize] == LeftToRight {
                        left = i;
                    }
                    i -= 1;
                }
                out.push(K_MINOR_RUN_START);
                for i in left..n {
                    out.push(i);
                    if word_dirs[i as usize] == Mix {
                        out.push(K_COMPLEX_WORD);
                    }
                }
                out.push(K_MINOR_RUN_END);
                start = left - 1;
            }
        }
    }
    let mut i = start;
    while i != end {
        if word_dirs[i as usize] == minor {
            let mut j = i;
            while j != end && word_dirs[j as usize] != major {
                j += major_step;
            }
            if j == end {
                j -= major_step;
            }
            while j != i && word_dirs[j as usize] != minor {
                j -= major_step;
            }
            out.push(K_MINOR_RUN_START);
            let mut k = j;
            while k != i {
                out.push(k);
                k -= major_step;
            }
            out.push(i);
            out.push(K_MINOR_RUN_END);
            i = j + major_step;
        } else {
            out.push(i);
            if word_dirs[i as usize] == Mix {
                out.push(K_COMPLEX_WORD);
            }
            i += major_step;
        }
    }
    out
}

/// `PAGE_RES_IT` position: block, paragraph, line, word indices (`w == None` = line-less block).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pos {
    b: usize,
    p: usize,
    l: usize,
    w: Option<usize>,
}

fn positions(page: &Page) -> Vec<Pos> {
    let mut v = Vec::new();
    for (b, blk) in page.blocks.iter().enumerate() {
        if blk.paragraphs.iter().all(|p| p.lines.is_empty()) {
            v.push(Pos {
                b,
                p: 0,
                l: 0,
                w: None,
            });
            continue;
        }
        for (p, para) in blk.paragraphs.iter().enumerate() {
            for (l, line) in para.lines.iter().enumerate() {
                for w in 0..line.words.len() {
                    v.push(Pos {
                        b,
                        p,
                        l,
                        w: Some(w),
                    });
                }
            }
        }
    }
    v
}

/// Tesseract result iterator (see the module note). Copyable (`Clone`); as in Tesseract, a copy can be
/// used to walk the lower levels while holding a position at an upper level.
#[derive(Clone, Debug)]
pub struct ResultIter<'a> {
    page: &'a Page,
    pos: Arc<Vec<Pos>>,
    it: usize,
    blob_index: usize,
    word_length: usize,
    bidi: bool,
    current_paragraph_is_ltr: bool,
    in_minor_direction: bool,
    at_beginning_of_minor_run: bool,
    preserve_interword_spaces: bool,
    line_separator: String,
    paragraph_separator: String,
    cached_line: Option<((usize, usize, usize), bool, Arc<[i32]>)>,
}

impl<'a> ResultIter<'a> {
    /// `GetIterator()` equivalent: iterator in reading order, at the logical start of the first word.
    pub fn new(page: &'a Page) -> Self {
        let mut r = Self::raw(page, true);
        r.current_paragraph_is_ltr = r.current_paragraph_is_ltr();
        r.move_to_logical_start_of_textline();
        r
    }
    /// `GetLTRIterator()` equivalent: strictly left-to-right iterator.
    pub fn new_ltr(page: &'a Page) -> Self {
        Self::raw(page, false)
    }

    fn raw(page: &'a Page, bidi: bool) -> Self {
        let mut r = ResultIter {
            page,
            pos: Arc::new(positions(page)),
            it: 0,
            blob_index: 0,
            word_length: 0,
            bidi,
            current_paragraph_is_ltr: true,
            in_minor_direction: false,
            at_beginning_of_minor_run: false,
            preserve_interword_spaces: false,
            line_separator: "\n".into(),
            paragraph_separator: "\n".into(),
            cached_line: None,
        };
        r.page_begin();
        r
    }

    /// `preserve_interword_spaces` parameter (inter-word spaces in the line text come from `WERD::space()`).
    pub fn set_preserve_interword_spaces(&mut self, v: bool) {
        self.preserve_interword_spaces = v;
    }
    /// `SetLineSeparator`
    pub fn set_line_separator(&mut self, s: &str) {
        self.line_separator = s.into();
    }
    /// `SetParagraphSeparator`
    pub fn set_paragraph_separator(&mut self, s: &str) {
        self.paragraph_separator = s.into();
    }
    /// The page the iterator walks.
    pub fn page(&self) -> &'a Page {
        self.page
    }

    // ------------------------------------------------------------ PAGE_RES_IT equivalent
    fn n(&self) -> usize {
        self.pos.len()
    }
    fn at(&self, i: usize) -> Option<Pos> {
        self.pos.get(i).copied()
    }
    fn block_i(&self, i: usize) -> Option<usize> {
        self.at(i).map(|p| p.b)
    }
    fn row_i(&self, i: usize) -> Option<(usize, usize, usize)> {
        self.at(i)
            .filter(|p| p.w.is_some())
            .map(|p| (p.b, p.p, p.l))
    }
    fn para_i(&self, i: usize) -> Option<(usize, usize)> {
        self.row_i(i).map(|(b, p, _)| (b, p))
    }
    fn cur_block(&self) -> Option<usize> {
        self.block_i(self.it)
    }
    fn prev_block(&self) -> Option<usize> {
        if self.it == 0 {
            None
        } else {
            self.block_i(self.it - 1)
        }
    }
    fn cur_row(&self) -> Option<(usize, usize, usize)> {
        self.row_i(self.it)
    }
    fn prev_row(&self) -> Option<(usize, usize, usize)> {
        if self.it == 0 {
            None
        } else {
            self.row_i(self.it - 1)
        }
    }
    fn cur_para(&self) -> Option<(usize, usize)> {
        self.para_i(self.it)
    }
    fn prev_para(&self) -> Option<(usize, usize)> {
        if self.it == 0 {
            None
        } else {
            self.para_i(self.it - 1)
        }
    }
    fn forward_with_empties(&mut self) {
        if self.it < self.n() {
            self.it += 1;
        }
    }
    fn forward(&mut self) {
        let mut j = self.it + 1;
        while j < self.n() && self.pos[j].w.is_none() {
            j += 1;
        }
        self.it = j.min(self.n());
    }
    fn forward_paragraph(&mut self) {
        while self.it + 1 < self.n()
            && self.block_i(self.it) == self.block_i(self.it + 1)
            && self.row_i(self.it + 1).is_some()
            && self.para_i(self.it) == self.para_i(self.it + 1)
        {
            self.it += 1;
        }
        self.forward_with_empties();
    }
    fn forward_block(&mut self) {
        while self.it + 1 < self.n() && self.block_i(self.it) == self.block_i(self.it + 1) {
            self.it += 1;
        }
        self.forward_with_empties();
    }
    fn restart_row_raw(&mut self) {
        if let Some(p) = self.at(self.it)
            && let Some(w) = p.w
        {
            self.it -= w;
        }
    }

    /// Index of the current symbol within the word (left to right).
    pub fn symbol_index(&self) -> usize {
        self.blob_index
    }
    /// Current block / paragraph / line / word / symbol data (if any).
    pub fn block(&self) -> Option<&'a Block> {
        self.cur_block().map(|b| &self.page.blocks[b])
    }
    pub fn paragraph(&self) -> Option<&'a Paragraph> {
        self.cur_para()
            .map(|(b, p)| &self.page.blocks[b].paragraphs[p])
    }
    pub fn line(&self) -> Option<&'a TextLine> {
        self.cur_row()
            .map(|(b, p, l)| &self.page.blocks[b].paragraphs[p].lines[l])
    }
    pub fn word(&self) -> Option<&'a WordResult> {
        let p = self.at(self.it)?;
        let w = p.w?;
        Some(&self.page.blocks[p.b].paragraphs[p.p].lines[p.l].words[w])
    }
    pub fn symbol(&self) -> Option<&'a SymbolResult> {
        self.word().and_then(|w| w.symbols.get(self.blob_index))
    }

    // ------------------------------------------------------------ PageIterator
    fn begin_word(&mut self, offset: usize) {
        match self.word() {
            None => {
                self.word_length = 0;
                self.blob_index = 0;
            }
            Some(w) => {
                self.word_length = w.symbols.len();
                self.blob_index = offset;
            }
        }
    }
    fn page_begin(&mut self) {
        self.it = 0;
        self.begin_word(0);
    }
    /// `PageIterator::RestartRow`: to the leftmost word of the line.
    pub fn restart_row(&mut self) {
        self.restart_row_raw();
        self.begin_word(0);
    }
    /// `PageIterator::RestartParagraph`: to the first (top-leftmost) word of the paragraph.
    pub fn restart_paragraph(&mut self) {
        let Some((tb, tp)) = self.cur_para() else {
            return;
        };
        let mut i = self.it - self.pos[self.it].w.unwrap();
        while i > 0 {
            let prev = self.pos[i - 1];
            if prev.b == tb
                && prev.p == tp
                && let Some(w) = prev.w
            {
                i = (i - 1) - w;
            } else {
                break;
            }
        }
        self.it = i;
        self.begin_word(0);
    }
    fn page_next(&mut self, mut level: Level) -> bool {
        if self.cur_block().is_none() {
            return false;
        }
        if self.word().is_none() {
            level = Level::Block;
        }
        match level {
            Level::Block => self.forward_block(),
            Level::Para => self.forward_paragraph(),
            Level::TextLine => loop {
                self.forward_with_empties();
                if self.it >= self.n() || self.cur_row() != self.prev_row() {
                    break;
                }
            },
            Level::Word => self.forward_with_empties(),
            Level::Symbol => {
                self.blob_index += 1;
                if self.blob_index >= self.word_length {
                    self.forward_with_empties();
                } else {
                    return true;
                }
            }
        }
        self.begin_word(0);
        self.cur_block().is_some()
    }
    fn page_is_at_beginning_of(&self, level: Level) -> bool {
        if self.cur_block().is_none() {
            return false;
        }
        if self.word().is_none() {
            return true;
        }
        match level {
            Level::Block => self.blob_index == 0 && self.cur_block() != self.prev_block(),
            Level::Para => {
                self.blob_index == 0
                    && (self.cur_block() != self.prev_block()
                        || self.cur_para() != self.prev_para())
            }
            Level::TextLine => self.blob_index == 0 && self.cur_row() != self.prev_row(),
            Level::Word => self.blob_index == 0,
            Level::Symbol => true,
        }
    }

    /// `Begin()`: to the start of the page (in the reading-order iterator, to the logical start of the first line).
    pub fn begin(&mut self) {
        self.page_begin();
        if self.bidi {
            self.current_paragraph_is_ltr = self.current_paragraph_is_ltr();
            self.in_minor_direction = false;
            self.at_beginning_of_minor_run = false;
            self.move_to_logical_start_of_textline();
        }
    }

    /// `Empty(level)`: is there no object at this level (end of page, image block or end of word).
    pub fn empty(&self, level: Level) -> bool {
        if self.cur_block().is_none() {
            return true;
        }
        if self.word().is_none() && level != Level::Block {
            return true;
        }
        level == Level::Symbol && self.blob_index >= self.word_length
    }

    /// `BoundingBox(level)`: box in original image coordinates.
    pub fn bounding_box(&self, level: Level) -> Option<BBox> {
        if self.empty(level) {
            return None;
        }
        Some(match level {
            Level::Block => self.block()?.bbox,
            Level::Para => self.paragraph()?.bbox,
            Level::TextLine => self.line()?.bbox,
            Level::Word => self.word()?.bbox,
            Level::Symbol => self.symbol()?.bbox,
        })
    }

    /// `Baseline(level)`: (x1, y1, x2, y2). At word/symbol level the word, above it the line box ends.
    pub fn baseline(&self, level: Level) -> Option<[i32; 4]> {
        let w = self.word()?;
        let l = self.line()?;
        if matches!(level, Level::Word | Level::Symbol) {
            Some(w.baseline.unwrap_or_else(|| derive_baseline(l, w.bbox)))
        } else {
            Some(l.baseline.unwrap_or_else(|| derive_baseline(l, l.bbox)))
        }
    }

    /// `BlockType()` (Unknown at the end of the page).
    pub fn block_kind(&self) -> BlockKind {
        self.block().map(|b| b.kind).unwrap_or(BlockKind::Unknown)
    }

    /// `Orientation()`: (orientation, writing direction, line order, skew angle).
    pub fn orientation(&self) -> (Orientation, WritingDirection, TextlineOrder, f32) {
        match self.block() {
            None => (
                Orientation::PageUp,
                WritingDirection::LeftToRight,
                TextlineOrder::TopToBottom,
                0.0,
            ),
            Some(b) => (
                b.orientation,
                b.writing_direction,
                b.textline_order,
                b.deskew_angle,
            ),
        }
    }

    /// `ParagraphInfo()`
    pub fn paragraph_info(&self) -> ParagraphInfo {
        match self.paragraph() {
            None => ParagraphInfo::default(),
            Some(p) => ParagraphInfo {
                justification: p.justification,
                is_list_item: p.is_list_item,
                is_crown: p.is_crown,
                first_line_indent: p.first_line_indent,
            },
        }
    }

    /// `RowAttributes()`: (line height = x_height + ascenders - descenders, descenders, ascenders).
    pub fn row_attributes(&self) -> Option<(f32, f32, f32)> {
        let l = self.line()?;
        Some((
            l.x_height + l.ascender - l.descender,
            l.descender,
            l.ascender,
        ))
    }

    /// `IsAtBeginningOf(level)`
    pub fn is_at_beginning_of(&self, level: Level) -> bool {
        if !self.bidi {
            return self.page_is_at_beginning_of(level);
        }
        if self.cur_block().is_none() {
            return false;
        }
        if self.word().is_none() {
            return true;
        }
        if level == Level::Symbol {
            return true;
        }
        let at_word_start = self.is_at_first_symbol_of_word();
        if level == Level::Word || !at_word_start {
            return at_word_start;
        }
        let Some(w_idx) = self.at(self.it).and_then(|p| p.w) else {
            return true;
        };
        let at_textline_start =
            self.first_logical_word_in_line(self.current_paragraph_is_ltr) == w_idx;
        if level == Level::TextLine || !at_textline_start {
            return at_textline_start;
        }
        let row_start = self.it - w_idx;
        let at_block_start =
            row_start == 0 || self.block_i(row_start) != self.block_i(row_start - 1);
        if level == Level::Block {
            return at_block_start;
        }
        at_block_start || self.para_i(row_start) != self.para_i(row_start - 1)
    }

    /// `IsAtFinalElement(level, element)`: does `level` end when advancing by `element`?
    pub fn is_at_final_element(&self, level: Level, element: Level) -> bool {
        if self.empty(element) {
            return true;
        }
        let mut next = self.clone();
        next.next(element);
        if next.empty(element) {
            return true;
        }
        let mut e = element;
        while e > level {
            e = e.up();
            if !next.is_at_beginning_of(e) {
                return false;
            }
        }
        true
    }

    /// `Next(level)`: to the start of the next `level` object; false at the end of the page.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self, level: Level) -> bool {
        if !self.bidi {
            return self.page_next(level);
        }
        if self.cur_block().is_none() {
            return false;
        }
        let mut level = level;
        if level == Level::Symbol {
            let order = self.calculate_blob_order();
            let mut nb = 0;
            while nb < order.len() && self.blob_index != order[nb] {
                nb += 1;
            }
            nb += 1;
            if nb < order.len() {
                self.begin_word(order[nb]);
                self.at_beginning_of_minor_run = false;
                return true;
            }
            level = Level::Word;
        }
        match level {
            Level::Block | Level::Para | Level::TextLine => {
                if !self.page_next(level) {
                    return false;
                }
                // 5.5.4 (#4601): recomputed at the beginning of a paragraph (was: within its first line)
                if self.page_is_at_beginning_of(Level::Para) {
                    self.current_paragraph_is_ltr = self.current_paragraph_is_ltr();
                }
                self.in_minor_direction = false;
                self.move_to_logical_start_of_textline();
                self.cur_block().is_some()
            }
            _ => {
                if self.word().is_none() {
                    return self.next(Level::Block);
                }
                let this_word_index = self.ltr_word_index();
                let wi = self.textline_order_cached(self.current_paragraph_is_ltr);
                let mut final_real_index = wi.len() as i32 - 1;
                while final_real_index > 0 && wi[final_real_index as usize] < 0 {
                    final_real_index -= 1;
                }
                for i in 0..final_real_index.max(0) as usize {
                    if wi[i] == this_word_index {
                        let mut j = i + 1;
                        while (j as i32) < final_real_index && wi[j] < 0 {
                            if wi[j] == K_MINOR_RUN_START {
                                self.in_minor_direction = true;
                            }
                            if wi[j] == K_MINOR_RUN_END {
                                self.in_minor_direction = false;
                            }
                            j += 1;
                        }
                        self.at_beginning_of_minor_run = wi[j - 1] == K_MINOR_RUN_START;
                        self.restart_row_raw();
                        self.it += wi[j] as usize;
                        self.begin_word(0);
                        self.move_to_logical_start_of_word();
                        return true;
                    }
                }
                self.next(Level::TextLine)
            }
        }
    }

    // ------------------------------------------------------------ LTRResultIterator
    /// `Confidence(level)`: from the mean of the word certainties at the level (from the current word
    /// to the end of the level — identical to Tesseract), `clamp(100 + 5 * mean, 0, 100)`.
    pub fn confidence(&self, level: Level) -> f32 {
        if self.word().is_none() {
            return 0.0;
        }
        let mut mean = 0.0f32;
        let mut count = 0i32;
        let mut r = self.clone();
        match level {
            Level::Block | Level::Para | Level::TextLine => loop {
                mean += r.word().map(|w| w.certainty).unwrap_or(0.0);
                count += 1;
                r.forward();
                let cont = match level {
                    Level::Block => r.cur_block() == r.prev_block(),
                    Level::Para => r.cur_block() == r.prev_block() && r.cur_para() == r.prev_para(),
                    _ => r.cur_row() == r.prev_row(),
                };
                if !cont || r.it >= r.n() {
                    break;
                }
            },
            Level::Word => {
                mean = self.word().map(|w| w.certainty).unwrap_or(0.0);
                count = 1;
            }
            Level::Symbol => {
                mean = self.symbol().map(|s| s.certainty).unwrap_or(0.0);
                count = 1;
            }
        }
        mean /= count as f32;
        certainty_to_conf(mean)
    }

    /// `WordFontAttributes()`
    pub fn word_font_attributes(&self) -> WordFont<'a> {
        let (Some(w), Some(l)) = (self.word(), self.line()) else {
            return WordFont {
                font_id: -1,
                ..Default::default()
            };
        };
        let row_height = l.x_height + l.ascender - l.descender;
        let yres = self.page.scaled_yres();
        let pointsize = if yres > 0 {
            ((row_height * 72.0f32 / yres as f32) as f64 + 0.5) as i32
        } else {
            0
        };
        match &w.font {
            Some(f) => WordFont {
                name: Some(f.name.as_str()),
                bold: f.bold,
                italic: f.italic,
                underlined: false,
                monospace: f.monospace,
                serif: f.serif,
                smallcaps: w.small_caps,
                pointsize,
                font_id: f.font_id,
            },
            None => WordFont {
                pointsize,
                font_id: -1,
                ..Default::default()
            },
        }
    }

    /// `WordRecognitionLanguage()`
    pub fn word_recognition_language(&self) -> Option<&'a str> {
        self.word().map(|w| w.lang.as_str())
    }
    /// `WordDirection()`
    pub fn word_direction(&self) -> StrongDirection {
        self.word()
            .map(word_direction)
            .unwrap_or(StrongDirection::Neutral)
    }
    /// `WordIsFromDictionary()` (SYSTEM_DAWG_PERM, FREQ_DAWG_PERM, USER_DAWG_PERM)
    pub fn word_is_from_dictionary(&self) -> bool {
        self.word().is_some_and(|w| matches!(w.permuter, 5..=7))
    }
    /// `WordIsNumeric()` (NUMBER_PERM)
    pub fn word_is_numeric(&self) -> bool {
        self.word().is_some_and(|w| w.permuter == 3)
    }
    /// `SymbolIsSuperscript()`
    pub fn symbol_is_superscript(&self) -> bool {
        self.symbol()
            .is_some_and(|s| s.script_pos == ScriptPos::Superscript)
    }
    /// `SymbolIsSubscript()`
    pub fn symbol_is_subscript(&self) -> bool {
        self.symbol()
            .is_some_and(|s| s.script_pos == ScriptPos::Subscript)
    }
    /// `SymbolIsDropcap()`
    pub fn symbol_is_dropcap(&self) -> bool {
        self.symbol()
            .is_some_and(|s| s.script_pos == ScriptPos::Dropcap)
    }
    /// `ChoiceIterator` alternatives of the current symbol (text, confidence).
    pub fn choices(&self) -> &'a [(String, f32)] {
        self.symbol().map(|s| s.choices.as_slice()).unwrap_or(&[])
    }
    /// `GetBestLSTMSymbolChoices()` (the word's CTC choices; raw)
    pub fn lstm_symbol_choices(&self) -> Option<&'a [Vec<(String, f32)>]> {
        self.word().map(|w| w.lstm_choices.as_slice())
    }
    /// `GetRawLSTMTimesteps()`
    pub fn lstm_timesteps(&self) -> Option<&'a [Vec<Vec<(String, f32)>>]> {
        self.word().map(|w| w.lstm_timesteps.as_slice())
    }

    /// `BlanksBeforeWord()`
    pub fn blanks_before_word(&self) -> i32 {
        if self.bidi {
            if self.word().is_none() || self.current_paragraph_is_ltr {
                return self.ltr_blanks_before_word();
            }
            return if self.is_at_beginning_of(Level::TextLine) {
                0
            } else {
                1
            };
        }
        self.ltr_blanks_before_word()
    }
    fn ltr_blanks_before_word(&self) -> i32 {
        self.word().map(|w| w.blanks_before).unwrap_or(1)
    }

    /// `GetUTF8Text(level)`: the text of the level (bidi-ordered with LRM/RLM marks in the reading-order iterator).
    pub fn utf8_text(&self, level: Level) -> Option<String> {
        self.word()?;
        if self.bidi {
            return Some(self.bidi_utf8_text(level));
        }
        let mut text = String::new();
        match level {
            Level::Symbol => text = self.symbol().map(|s| s.text.clone()).unwrap_or_default(),
            Level::Word => text = self.word()?.text.clone(),
            _ => {
                let mut r = self.clone();
                loop {
                    let eop;
                    loop {
                        loop {
                            text.push_str(r.word().map(|w| w.text.as_str()).unwrap_or(""));
                            text.push(' ');
                            r.forward();
                            if r.cur_row() != r.prev_row() {
                                break;
                            }
                        }
                        text.pop();
                        text.push_str(&self.line_separator);
                        let e = r.cur_block() != r.prev_block() || r.cur_para() != r.prev_para();
                        if level == Level::TextLine || e {
                            eop = e;
                            break;
                        }
                    }
                    if eop {
                        text.push_str(&self.paragraph_separator);
                    }
                    if !(level == Level::Block
                        && r.cur_block().is_some()
                        && r.cur_block() == r.prev_block())
                    {
                        break;
                    }
                }
            }
        }
        Some(text)
    }

    // ------------------------------------------------------------ ResultIterator (bidi)
    /// `ParagraphIsLtr()` (computed in the reading-order iterator; always true in the LTR iterator).
    pub fn paragraph_is_ltr(&self) -> bool {
        if self.bidi {
            self.current_paragraph_is_ltr
        } else {
            true
        }
    }

    fn current_paragraph_is_ltr(&self) -> bool {
        self.paragraph().is_none_or(paragraph_is_ltr)
    }

    fn calculate_blob_order(&self) -> Vec<usize> {
        let context_is_ltr = self.current_paragraph_is_ltr ^ self.in_minor_direction;
        if self.empty(Level::Word) {
            return Vec::new();
        }
        let n = self.word_length;
        if context_is_ltr {
            return (0..n).collect();
        }
        let w = self.word().unwrap();
        let mut t: Vec<u8> = (0..n)
            .map(|i| w.symbols.get(i).map(sym_dir).unwrap_or(U_OTHER_NEUTRAL))
            .collect();
        // Step 1: European number sequences
        for i in 0..n.saturating_sub(2) {
            if t[i] == U_EURO_NUM
                && t[i + 2] == U_EURO_NUM
                && (t[i + 1] == U_EURO_NUM_SEP || t[i + 1] == U_COMMON_NUM_SEP)
            {
                t[i + 1] = U_EURO_NUM;
            }
        }
        for i in 0..n {
            if t[i] == U_EURO_NUM_TERM {
                let mut j = i + 1;
                while j < n && t[j] == U_EURO_NUM_TERM {
                    j += 1;
                }
                if j < n && t[j] == U_EURO_NUM {
                    for k in t.iter_mut().take(j).skip(i) {
                        *k = U_EURO_NUM;
                    }
                }
                let mut j = i as i64 - 1;
                while j > -1 && t[j as usize] == U_EURO_NUM_TERM {
                    j -= 1;
                }
                if j > -1 && t[j as usize] == U_EURO_NUM {
                    for k in t.iter_mut().take(i + 1).skip(j as usize) {
                        *k = U_EURO_NUM;
                    }
                }
            }
        }
        // One common separator between Arabic-Indic digits belongs to the number.
        for i in 0..n.saturating_sub(2) {
            if t[i] == U_ARABIC_NUM && t[i + 1] == U_COMMON_NUM_SEP && t[i + 2] == U_ARABIC_NUM {
                t[i + 1] = U_ARABIC_NUM;
            }
        }
        // Step 2: L or R
        let mut i = 0;
        while i < n {
            let ti = t[i];
            if ti == U_LTR || ti == U_EURO_NUM {
                let mut last_good = i;
                for j in i + 1..n {
                    let tj = t[j];
                    if tj == U_LTR || tj == U_EURO_NUM {
                        last_good = j;
                    } else if tj == U_COMMON_NUM_SEP || tj == U_OTHER_NEUTRAL {
                    } else {
                        break;
                    }
                }
                for k in t.iter_mut().take(last_good + 1).skip(i) {
                    *k = U_LTR;
                }
                i = last_good + 1;
            } else {
                t[i] = if ti == U_ARABIC_NUM { U_LTR } else { U_RTL };
                i += 1;
            }
        }
        let mut out = Vec::with_capacity(n);
        let mut i = n as i64 - 1;
        while i >= 0 {
            if t[i as usize] == U_RTL {
                out.push(i as usize);
                i -= 1;
            } else {
                let mut j = i - 1;
                while j >= 0 && t[j as usize] != U_RTL {
                    j -= 1;
                }
                for k in j + 1..=i {
                    out.push(k as usize);
                }
                i = j;
            }
        }
        out
    }

    /// `CalculateTextlineOrder(paragraph_is_ltr, *this, &word_indices)`: the line's LTR word directions.
    fn calculate_textline_order_for(&self, paragraph_is_ltr: bool) -> Vec<i32> {
        let Some(line) = self.line() else {
            return Vec::new();
        };
        if line.words.is_empty() {
            return Vec::new();
        }
        let dirs: Vec<StrongDirection> = line.words.iter().map(word_direction).collect();
        calculate_textline_order(paragraph_is_ltr, &dirs)
    }

    fn textline_order_cached(&mut self, paragraph_is_ltr: bool) -> Arc<[i32]> {
        let Some(row) = self.cur_row() else {
            return Arc::from([]);
        };
        if let Some((cached_row, cached_ltr, ref order)) = self.cached_line
            && cached_row == row
            && cached_ltr == paragraph_is_ltr
        {
            return Arc::clone(order);
        }
        let order: Arc<[i32]> = self.calculate_textline_order_for(paragraph_is_ltr).into();
        self.cached_line = Some((row, paragraph_is_ltr, Arc::clone(&order)));
        order
    }

    fn textline_order_ref(&self, paragraph_is_ltr: bool) -> std::borrow::Cow<'_, [i32]> {
        let Some(row) = self.cur_row() else {
            return std::borrow::Cow::Borrowed(&[]);
        };
        if let Some((cached_row, cached_ltr, ref order)) = self.cached_line
            && cached_row == row
            && cached_ltr == paragraph_is_ltr
        {
            return std::borrow::Cow::Borrowed(order);
        }
        std::borrow::Cow::Owned(self.calculate_textline_order_for(paragraph_is_ltr))
    }

    fn first_logical_word_in_line(&self, paragraph_is_ltr: bool) -> usize {
        if let Some(row) = self.cur_row()
            && let Some((cached_row, cached_ltr, ref order)) = self.cached_line
            && cached_row == row
            && cached_ltr == paragraph_is_ltr
        {
            return order
                .iter()
                .copied()
                .find(|&x| x >= 0)
                .map_or(0, |x| x as usize);
        }
        if paragraph_is_ltr
            && let Some(line) = self.line()
            && let Some(first) = line.words.first()
            && word_direction(first) != StrongDirection::RightToLeft
        {
            return 0;
        }
        self.calculate_textline_order_for(paragraph_is_ltr)
            .into_iter()
            .find(|&x| x >= 0)
            .map_or(0, |x| x as usize)
    }

    fn ltr_word_index(&self) -> i32 {
        self.at(self.it).and_then(|p| p.w).unwrap_or(0) as i32
    }

    fn move_to_logical_start_of_word(&mut self) {
        if self.word_length == 0 {
            self.begin_word(0);
            return;
        }
        let order = self.calculate_blob_order();
        if order.is_empty() || order[0] == 0 {
            return;
        }
        self.begin_word(order[0]);
    }

    fn is_at_final_symbol_of_word(&self) -> bool {
        if self.word().is_none() {
            return true;
        }
        let order = self.calculate_blob_order();
        order.last().is_none_or(|&b| b == self.blob_index)
    }

    fn is_at_first_symbol_of_word(&self) -> bool {
        if self.word().is_none() {
            return true;
        }
        let order = self.calculate_blob_order();
        order.first().is_none_or(|&b| b == self.blob_index)
    }

    fn append_suffix_marks(&self, text: &mut String) {
        if self.word().is_none() {
            return;
        }
        let reading_ltr = self.current_paragraph_is_ltr ^ self.in_minor_direction;
        let order = self.textline_order_ref(self.current_paragraph_is_ltr);
        let this_word_index = self.ltr_word_index();
        let Some(mut i) = order.iter().position(|&x| x == this_word_index) else {
            return;
        };
        let mut last_non_word_mark = 0;
        i += 1;
        while i < order.len() && order[i] < 0 {
            last_non_word_mark = order[i];
            i += 1;
        }
        if last_non_word_mark == K_COMPLEX_WORD {
            text.push_str(if reading_ltr { LRM } else { RLM });
        } else if last_non_word_mark == K_MINOR_RUN_END {
            text.push_str(if self.current_paragraph_is_ltr {
                LRM
            } else {
                RLM
            });
        }
    }

    fn move_to_logical_start_of_textline(&mut self) {
        if !self.page_is_at_beginning_of(Level::TextLine) {
            self.restart_row();
        }
        let wi = self.textline_order_cached(self.current_paragraph_is_ltr);
        let mut i = 0;
        while i < wi.len() && wi[i] < 0 {
            if wi[i] == K_MINOR_RUN_START {
                self.in_minor_direction = true;
            } else if wi[i] == K_MINOR_RUN_END {
                self.in_minor_direction = false;
            }
            i += 1;
        }
        if self.in_minor_direction {
            self.at_beginning_of_minor_run = true;
        }
        if i >= wi.len() {
            return;
        }
        let step = wi[i] as usize;
        if step > 0 {
            self.it += step;
            self.begin_word(0);
        }
        self.move_to_logical_start_of_word();
    }

    fn bidi_utf8_text(&self, level: Level) -> String {
        let mut text = String::new();
        match level {
            Level::Block => {
                let mut pp = self.clone();
                let blk = self.cur_block();
                loop {
                    pp.append_utf8_paragraph_text(&mut text);
                    if !(pp.next(Level::Para) && pp.cur_block() == blk) {
                        break;
                    }
                }
            }
            Level::Para => self.append_utf8_paragraph_text(&mut text),
            Level::TextLine => {
                let mut it = self.clone();
                it.move_to_logical_start_of_textline();
                it.iterate_and_append_utf8_textline_text(&mut text);
            }
            Level::Word => self.append_utf8_word_text(&mut text),
            Level::Symbol => {
                // Tesseract: the mark is appended but immediately overwritten by `text = ...`.
                text = self.symbol().map(|s| s.text.clone()).unwrap_or_default();
                if self.is_at_final_symbol_of_word() {
                    self.append_suffix_marks(&mut text);
                }
            }
        }
        text
    }

    fn append_utf8_word_text(&self, text: &mut String) {
        let Some(w) = self.word() else { return };
        let reading_ltr = self.current_paragraph_is_ltr ^ self.in_minor_direction;
        if self.at_beginning_of_minor_run {
            text.push_str(if reading_ltr { LRM } else { RLM });
        }
        for i in self.calculate_blob_order() {
            if let Some(s) = w.symbols.get(i) {
                text.push_str(&s.text);
            }
        }
        self.append_suffix_marks(text);
    }

    fn iterate_and_append_utf8_textline_text(&mut self, text: &mut String) {
        if self.empty(Level::Word) {
            self.next(Level::Word);
            return;
        }
        let mut words_appended = 0;
        loop {
            let num_spaces = if self.preserve_interword_spaces {
                self.word().map(|w| w.blanks_before).unwrap_or(0)
            } else {
                (words_appended > 0) as i32
            };
            for _ in 0..num_spaces {
                text.push(' ');
            }
            self.append_utf8_word_text(text);
            words_appended += 1;
            if !(self.next(Level::Word) && !self.is_at_beginning_of(Level::TextLine)) {
                break;
            }
        }
        text.push_str(&self.line_separator);
        if self.is_at_beginning_of(Level::Para) {
            text.push_str(&self.paragraph_separator);
        }
    }

    fn append_utf8_paragraph_text(&self, text: &mut String) {
        let mut it = self.clone();
        it.restart_paragraph();
        it.move_to_logical_start_of_textline();
        if it.empty(Level::Word) {
            return;
        }
        loop {
            it.iterate_and_append_utf8_textline_text(text);
            if !(it.cur_block().is_some() && !it.is_at_beginning_of(Level::Para)) {
                break;
            }
        }
    }
}

/// If baseline ends are not given, derives them from the line's slope/offset (like Tesseract's
/// `row->base_line(x) + 0.5` truncation).
fn derive_baseline(l: &TextLine, b: BBox) -> [i32; 4] {
    let y = |x: i32| {
        (l.baseline_slope as f64 * x as f64 + l.baseline_offset as f64 + 0.5).floor() as i32
    };
    if l.baseline_slope == 0.0 && l.baseline_offset == 0.0 {
        return [b.left, b.bottom, b.right, b.bottom];
    }
    [b.left, y(b.left), b.right, y(b.right)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One line whose words, and the symbols of each, are given left to right
    /// as they stand on the page.
    fn page(words: &[&str]) -> Page {
        let words = words
            .iter()
            .map(|text| WordResult {
                text: (*text).into(),
                symbols: text
                    .chars()
                    .map(|c| SymbolResult {
                        text: c.into(),
                        ..Default::default()
                    })
                    .collect(),
                blanks_before: 1,
                ..Default::default()
            })
            .collect();
        Page {
            blocks: vec![Block {
                paragraphs: vec![Paragraph {
                    lines: vec![TextLine {
                        words,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// The line in reading order, without the marks added for plain text.
    fn read(words: &[&str]) -> String {
        let page = page(words);
        let mut it = page.iter();
        let mut out = Vec::new();
        loop {
            let text = it.utf8_text(Level::Word).unwrap_or_default();
            out.push(
                text.trim()
                    .replace(['\u{200e}', '\u{200f}'], "")
                    .to_string(),
            );
            if !it.next(Level::Word) {
                return out.join(" ");
            }
        }
    }

    fn seen(text: &str) -> String {
        text.chars().rev().collect()
    }

    #[test]
    fn a_standalone_year_does_not_choose_the_paragraph_direction() {
        let year_word = "عام";
        for year in ["1011", "١٠١١", "١٩٤٨", "١٢/٣٤"] {
            let geometric = [year, &seen(year_word)];
            assert_eq!(read(&geometric), format!("{year_word} {year}"));
            assert!(!paragraph_is_ltr(&page(&geometric).blocks[0].paragraphs[0]));
            assert_eq!(read(&["Year", year]), format!("Year {year}"));
            assert_eq!(read(&[year]), year);
        }
    }

    #[test]
    fn an_arabic_page_number_keeps_its_parentheses() {
        let geometric = ["(١٠)", &seen("رقم"), &seen("صفحة")];
        let p = page(&geometric);
        assert!(!paragraph_is_ltr(&p.blocks[0].paragraphs[0]));
        let mut it = p.iter();
        assert!(!it.paragraph_is_ltr());
        assert!(it.next(Level::Word) && it.next(Level::Word));
        assert_eq!(
            read(&geometric)
                .split_whitespace()
                .last()
                .unwrap()
                .chars()
                .collect::<Vec<_>>(),
            ['(', '١', '٠', ')'],
        );
        assert_eq!(it.word_direction(), StrongDirection::LeftToRight);
    }

    #[test]
    fn an_arabic_date_split_into_words_keeps_its_groups_together() {
        for separator in ["/", "."] {
            let geometric = [
                "١٠",
                separator,
                "١١",
                &seen("في"),
                &seen("كان"),
                &seen("ذلك"),
            ];
            assert_eq!(read(&geometric), format!("ذلك كان في ١٠ {separator} ١١"));
        }
    }

    #[test]
    fn arabic_indic_digits_keep_their_order_beside_letters() {
        let year = "\u{661}\u{669}\u{664}\u{668}";
        let letters = "\u{639}\u{627}\u{645}";
        let hello = "\u{633}\u{644}\u{627}\u{645}";
        // Letters stand right of the number they precede.
        let joined = format!("{year}{}", seen(letters));
        let logical = format!("{letters}{year}");
        assert_eq!(read(&[&joined]), logical, "alone");
        assert_eq!(
            read(&[&joined, &seen(hello)]),
            format!("{hello} {logical}"),
            "in a right-to-left line"
        );
        assert_eq!(
            read(&["In", "the", &joined, "book"]),
            format!("In the {logical} book"),
            "in a left-to-right line"
        );
        let both = format!("{}{year}{}", seen("\u{645}"), seen(letters));
        assert_eq!(read(&[&both]), format!("{letters}{year}\u{645}"));
    }

    #[test]
    fn arabic_indic_separators_follow_the_bidi_algorithm() {
        let (a, b) = ("\u{661}\u{662}", "\u{663}\u{664}");
        let letter = "\u{645}";
        // A single common separator belongs to the number; a hyphen does not.
        for (separator, together) in [("/", true), (".", true), ("-", false)] {
            let logical = format!("{letter}{a}{separator}{b}");
            let page = if together {
                format!("{a}{separator}{b}{letter}")
            } else {
                format!("{b}{separator}{a}{letter}")
            };
            assert_eq!(read(&[&page]), logical, "{separator}");
        }
    }

    #[test]
    fn european_digits_latin_and_plain_numbers_read_as_before() {
        let letters = "\u{639}\u{627}\u{645}";
        let joined = format!("1948{}", seen(letters));
        assert_eq!(read(&[&joined]), format!("{letters}1948"));
        let latin = format!("PDF{}", seen(letters));
        assert_eq!(
            read(&[&latin, &seen(letters)]),
            format!("{letters} {letters}PDF")
        );
        let year = "\u{661}\u{669}\u{664}\u{668}";
        assert_eq!(
            read(&[year, &seen(letters), &seen(letters)]),
            format!("{letters} {letters} {year}")
        );
        assert_eq!(read(&["Plain", "1948", "text"]), "Plain 1948 text");
    }
}
