//! The text review's model (A25), ported from `app/utils/textReview.ts` and `useTextReview.ts`: a
//! page's paragraphs in its regions, a draft of edits per page with its own undo, the word corrections
//! a draft can apply to the OCR layer, and the page as copied or exported from the draft.
//!
//! Edits stay a draft for copying and DOCX until Apply. Only a correction that keeps every word in
//! place (same count, same spacing) can change the PDF; the engine replaces those words in the layer.
use super::layout::{self, Direction, Kind, Layout, Region};
use crate::history::pages::{PageMap, Slot};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

/// `DOCUMENT_TEXT_CATALOG` page, as the review reads it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub number: u32,
    pub text: String,
    /// True when the source catalog omitted undecodable glyphs.
    pub incomplete: bool,
    pub layout: Option<Layout>,
    /// Original stored EVB OCR word ordinal for each token of each layout paragraph (`layout::read_mapped`).
    pub word_map: Option<layout::WordMap>,
    /// The page text changes with every new reading of it; drafts are kept per digest.
    pub digest: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Choice {
    Auto,
    Ltr,
    Rtl,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Paragraph {
    pub id: usize,
    pub source: String,
    pub text: String,
    pub direction: Choice,
    pub kind: Option<Kind>,
}

/// A table cell's place in the grid.
#[derive(Clone, Debug, PartialEq)]
pub struct CellPlace {
    pub row: u32,
    pub col: u32,
    pub row_span: u32,
    pub col_span: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub paragraphs: Vec<usize>,
    pub cell: Option<CellPlace>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewRegion {
    pub direction: Direction,
    pub kind: Option<Kind>,
    pub columns: usize,
    pub groups: Vec<Group>,
}

fn is_space(c: char) -> bool {
    layout::is_space(c)
}

/// `/\S+/gu`
fn words(text: &str) -> Vec<&str> {
    layout::split_words(text)
}

/// `text.replace(/\S+/gu, '#')`
fn shape(text: &str) -> String {
    let mut out = String::new();
    let mut in_word = false;
    for c in text.chars() {
        if is_space(c) {
            out.push(c);
            in_word = false;
        } else if !in_word {
            out.push('#');
            in_word = true;
        }
    }
    out
}

/// `joinTextLines`: lines of a paragraph as one, a line-end hyphen joining its word.
pub fn join_lines(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // `(\p{L})[-\u00ad][ \t]*\n[ \t]*(?=\p{Ll})` -> the letter
        if (c == '-' || c == '\u{00ad}') && out.chars().last().is_some_and(layout::is_letter_char) {
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j], ' ' | '\t') {
                j += 1;
            }
            if j < chars.len() && chars[j] == '\n' {
                let mut k = j + 1;
                while k < chars.len() && matches!(chars[k], ' ' | '\t') {
                    k += 1;
                }
                if k < chars.len() && layout::starts_lowercase(&chars[k].to_string()) {
                    i = k;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    // `([^\n])[ \t]*\n(?![ \t]*\n)[ \t]*` -> `$1 `
    let chars: Vec<char> = out.chars().collect();
    let mut joined = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '\n' {
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j], ' ' | '\t') {
                j += 1;
            }
            if j < chars.len() && chars[j] == '\n' {
                let mut k = j + 1;
                while k < chars.len() && matches!(chars[k], ' ' | '\t') {
                    k += 1;
                }
                let blank_next = k < chars.len() && chars[k] == '\n';
                if !blank_next {
                    joined.push(c);
                    joined.push(' ');
                    i = k;
                    continue;
                }
            }
        }
        joined.push(c);
        i += 1;
    }
    joined.trim().to_owned()
}

fn is_syriac(c: char) -> bool {
    matches!(c, '\u{0700}'..='\u{074F}' | '\u{0860}'..='\u{086F}')
}

fn is_latin(c: char) -> bool {
    layout::is_letter_char(c)
        && matches!(c, 'A'..='Z' | 'a'..='z' | 'ª' | 'º' | '\u{00C0}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}'
            | '\u{2C60}'..='\u{2C7F}' | '\u{A720}'..='\u{A7FF}' | '\u{AB30}'..='\u{AB6F}' | '\u{FF21}'..='\u{FF3A}' | '\u{FF41}'..='\u{FF5A}')
}

/// `resolveDocxParagraphDirection`: whether a paragraph reads right to left. Short Latin sigla before
/// Syriac, and a short upper-case label before Semitic text, do not make it left to right.
/// D28: the Latin and Syriac scripts are read by their Unicode blocks, without the script property.
pub fn paragraph_rtl(text: &str, fallback_rtl: bool) -> bool {
    let direction = layout::strong_direction(text);
    let trimmed = text.trim_start_matches(is_space);
    if direction == Some(Direction::Ltr) {
        let sigla: String = trimmed.chars().take_while(|c| is_latin(*c)).collect();
        let after = &trimmed[sigla.len()..];
        let rest = after.trim_start_matches(is_space);
        if (1..=3).contains(&sigla.chars().count())
            && rest.len() < after.len()
            && rest.chars().next().is_some_and(is_syriac)
        {
            let syriac = text
                .chars()
                .filter(|c| layout::is_letter_char(*c) && is_syriac(*c))
                .count();
            let latin = text.chars().filter(|c| is_latin(*c)).count();
            if syriac >= 12 && syriac > 3 * latin {
                return true;
            }
        }
        if text.chars().any(layout::is_rtl_strong) {
            let upper: String = trimmed
                .chars()
                .take_while(|c| c.is_uppercase() && layout::is_letter_char(*c))
                .collect();
            let n = upper.chars().count();
            let mut after = &trimmed[upper.len()..];
            if let Some(stripped) = after.strip_prefix(['.', ')', ']', ':']) {
                after = stripped;
            }
            let spaced = after.trim_start_matches(is_space).len() < after.len();
            if (1..=4).contains(&n) && spaced {
                let balance: i64 = text
                    .chars()
                    .map(|c| {
                        if layout::is_rtl_strong(c) {
                            1
                        } else if layout::is_ltr_strong(c) {
                            -1
                        } else {
                            0
                        }
                    })
                    .sum();
                return balance > 0;
            }
        }
    }
    match direction {
        None => fallback_rtl && text.chars().any(layout::is_letter_char),
        Some(direction) => direction == Direction::Rtl,
    }
}

/// `paragraphDirection`.
pub fn direction_of(paragraph: &Paragraph) -> Direction {
    match paragraph.direction {
        Choice::Ltr => Direction::Ltr,
        Choice::Rtl => Direction::Rtl,
        Choice::Auto if paragraph_rtl(&paragraph.text, false) => Direction::Rtl,
        Choice::Auto => Direction::Ltr,
    }
}

/// `pageLayout`: the layer's layout, or the page text as one column of blank-line paragraphs.
pub fn page_layout(page: &Page) -> Layout {
    if let Some(layout) = page
        .layout
        .as_ref()
        .filter(|layout| !layout.regions.is_empty())
    {
        return layout.clone();
    }
    let paragraphs = split_blank_lines(page.text.trim());
    Layout {
        regions: vec![Region {
            columns: vec![paragraphs],
            direction: Direction::Ltr,
            kind: None,
            heading_level: None,
            table: None,
        }],
    }
}

/// `text.split(/\r?\n\s*\r?\n/gu)`: a separator runs from a line break through the last line break
/// of the white space after it, when that space holds another.
fn split_blank_lines(text: &str) -> Vec<String> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut from = 0;
    let mut i = 0;
    while i < chars.len() {
        if chars[i].1 != '\n' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let mut last_break = None;
        while j < chars.len() && is_space(chars[j].1) {
            if chars[j].1 == '\n' {
                last_break = Some(j);
            }
            j += 1;
        }
        let Some(last) = last_break else {
            i += 1;
            continue;
        };
        let mut cut = chars[i].0;
        if i > 0 && chars[i - 1].1 == '\r' {
            cut = chars[i - 1].0;
        }
        out.push(text[from..cut].to_owned());
        from = chars[last].0 + 1;
        i = last + 1;
    }
    out.push(text[from..].to_owned());
    out
}

/// `createReviewLayout`: the page's paragraphs, each once, in the regions and cells that hold them.
pub fn review_layout(page: &Page) -> (Vec<Paragraph>, Vec<ReviewRegion>) {
    let owned;
    let layout = match page
        .layout
        .as_ref()
        .filter(|layout| !layout.regions.is_empty())
    {
        Some(layout) => layout,
        None => {
            owned = page_layout(page);
            &owned
        }
    };
    let mut paragraphs = Vec::new();
    let regions = layout
        .regions
        .iter()
        .map(|region| {
            let mut group = |texts: &[String], cell: Option<CellPlace>| Group {
                paragraphs: texts
                    .iter()
                    .map(|source| {
                        let id = paragraphs.len();
                        paragraphs.push(Paragraph {
                            id,
                            source: source.clone(),
                            text: source.clone(),
                            direction: Choice::Auto,
                            kind: region.kind,
                        });
                        id
                    })
                    .collect(),
                cell,
            };
            let groups = match &region.table {
                Some(table) => table
                    .cells
                    .iter()
                    .map(|cell| {
                        group(
                            &cell.paragraphs,
                            Some(CellPlace {
                                row: cell.row,
                                col: cell.col,
                                row_span: cell.row_span.unwrap_or(1),
                                col_span: cell.col_span.unwrap_or(1),
                            }),
                        )
                    })
                    .collect(),
                None => region
                    .columns
                    .iter()
                    .map(|texts| group(texts, None))
                    .collect(),
            };
            ReviewRegion {
                direction: region.direction,
                kind: region.kind,
                columns: region
                    .table
                    .as_ref()
                    .map_or(region.columns.len(), |t| t.cols as usize),
                groups,
            }
        })
        .collect();
    (paragraphs, regions)
}

/// `ocrCorrection`: the words of a page whose edits keep every word in place, as the engine's
/// `ocrCorrection` mutation; none when any edit adds, removes, moves, or modifies a merged/unmapped word.
pub fn correction(page: &Page, paragraphs: &[Paragraph]) -> Option<Value> {
    let word_map = page.word_map.as_ref()?;
    if word_map.len() != paragraphs.len() {
        return None;
    }
    if !paragraphs.iter().any(|p| p.source != p.text) {
        return None;
    }
    let mut changes: Vec<(usize, &str, &str)> = Vec::new();
    for (paragraph, stored_indices) in paragraphs.iter().zip(word_map) {
        if paragraph.source == paragraph.text {
            let count = paragraph
                .source
                .split(is_space)
                .filter(|word| !word.is_empty())
                .count();
            if count != stored_indices.len() {
                return None;
            }
            continue;
        }
        let before = words(&paragraph.source);
        let after = words(&paragraph.text);
        if before.len() != after.len()
            || before.len() != stored_indices.len()
            || shape(&paragraph.source) != shape(&paragraph.text)
        {
            return None;
        }
        for ((word, replacement), &stored_index) in before.iter().zip(&after).zip(stored_indices) {
            if word != replacement {
                let index = stored_index?;
                if replacement.encode_utf16().count() > 4096
                    || replacement
                        .chars()
                        .any(|c| c.is_control() || c as u32 > 0xFFFF)
                {
                    return None;
                }
                changes.push((index, *word, *replacement));
            }
        }
    }
    if changes.is_empty() {
        return None;
    }
    changes.sort_by_key(|&(index, _, _)| index);
    if changes.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    Some(json!({
        "pageIndex": page.number - 1,
        "words": changes
            .into_iter()
            .map(|(index, before, after)| json!({"index": index, "before": before, "after": after}))
            .collect::<Vec<_>>(),
    }))
}

/// The PDF text layer follows stored word order, even when Review reads
/// a table right first. A joined hyphen can leave a word without an ordinal.
pub(crate) fn stored_order<'a>(
    map: Option<&layout::WordMap>,
    paragraphs: &'a [Paragraph],
) -> Option<Vec<(usize, &'a Paragraph)>> {
    let mut order: Vec<_> = paragraphs.iter().enumerate().collect();
    if let Some(map) = map {
        if map.len() != paragraphs.len() {
            return None;
        }
        order.sort_by_key(|&(i, _)| map[i].iter().flatten().next().copied());
    }
    Some(order)
}

fn align_page_words<'a>(
    map: Option<&layout::WordMap>,
    tokens: &[(&str, usize, usize)],
    paragraphs: &'a [Paragraph],
) -> Option<Vec<(&'a Paragraph, usize, usize)>> {
    let mut cursor = 0;
    let mut spans = Vec::with_capacity(paragraphs.len());
    for (index, paragraph) in stored_order(map, paragraphs)? {
        let ws = words(&paragraph.source);
        if map.is_some_and(|map| {
            !map[index]
                .iter()
                .copied()
                .eq((cursor..cursor + ws.len()).map(Some))
        }) || cursor + ws.len() > tokens.len()
            || ws
                .iter()
                .enumerate()
                .any(|(i, w)| tokens[cursor + i].0 != *w)
        {
            return None;
        }
        spans.push((paragraph, cursor, cursor + ws.len()));
        cursor += ws.len();
    }
    (cursor == tokens.len()).then_some(spans)
}

/// Fallback when sequential alignment fails (e.g. a layout omitted a header or footer):
/// match each edited paragraph uniquely in `tokens` without overlaps (`alignEditedParagraphs`).
fn align_edited_paragraphs<'a>(
    tokens: &[(&str, usize, usize)],
    paragraphs: &'a [Paragraph],
) -> Option<Vec<(&'a Paragraph, usize, usize)>> {
    let mut aligned = Vec::new();
    let mut claimed: Vec<(usize, usize)> = Vec::new();
    for paragraph in paragraphs.iter().filter(|p| p.source != p.text) {
        let ws = words(&paragraph.source);
        if ws.is_empty() || ws.len() > tokens.len() {
            return None;
        }
        let mut found = None;
        for start in 0..=(tokens.len() - ws.len()) {
            if ws
                .iter()
                .enumerate()
                .all(|(i, w)| tokens[start + i].0 == *w)
            {
                if found.is_some() {
                    return None;
                }
                found = Some(start);
            }
        }
        let start = found?;
        let end = start + ws.len();
        if claimed.iter().any(|&(from, to)| start < to && end > from) {
            return None;
        }
        claimed.push((start, end));
        aligned.push((paragraph, start, end));
    }
    Some(aligned)
}

/// Formats one edited paragraph span against the page's original tokens and separators,
/// keeping untouched words' original line breaks (`formatEditedSpan`).
fn format_edited_span(
    page_text: &str,
    span_tokens: &[(&str, usize, usize)],
    paragraph: &Paragraph,
) -> String {
    if span_tokens.is_empty() {
        return paragraph.text.clone();
    }
    let span_start = span_tokens[0].1;
    let span_end = span_tokens[span_tokens.len() - 1].2;
    let before = words(&paragraph.source);
    let after = words(&paragraph.text);
    if after.is_empty() {
        return String::new();
    }
    if before.len() == after.len() && shape(&paragraph.source) == shape(&paragraph.text) {
        let mut out = String::new();
        let mut cursor = span_start;
        for (i, token) in span_tokens.iter().enumerate() {
            out.push_str(&page_text[cursor..token.1]);
            out.push_str(after[i]);
            cursor = token.2;
        }
        out.push_str(&page_text[cursor..span_end]);
        return out;
    }
    // Preserve whitespace-only edits, explicit newlines, or custom spacing directly.
    let same_words =
        before.len() == after.len() && before.iter().zip(&after).all(|(lhs, rhs)| lhs == rhs);
    if same_words || paragraph.text.contains(['\r', '\n']) || paragraph.text != after.join(" ") {
        return paragraph.text.clone();
    }
    let min_len = before.len().min(after.len());
    let mut prefix_len = 0;
    while prefix_len < min_len && before[prefix_len] == after[prefix_len] {
        prefix_len += 1;
    }
    let mut suffix_len = 0;
    while suffix_len < min_len - prefix_len
        && before[before.len() - 1 - suffix_len] == after[after.len() - 1 - suffix_len]
    {
        suffix_len += 1;
    }
    let middle = &after[prefix_len..(after.len() - suffix_len)];
    let prefix_text = if prefix_len > 0 {
        &page_text[span_start..span_tokens[prefix_len - 1].2]
    } else {
        ""
    };
    let suffix_start_idx = before.len() - suffix_len;
    let suffix_text = if suffix_len > 0 {
        &page_text[span_tokens[suffix_start_idx].1..span_end]
    } else {
        ""
    };
    if middle.is_empty() {
        if prefix_text.is_empty() {
            return suffix_text.to_owned();
        }
        if suffix_text.is_empty() {
            return prefix_text.to_owned();
        }
        let removed_slice =
            &page_text[span_tokens[prefix_len - 1].2..span_tokens[suffix_start_idx].1];
        let sep = if removed_slice.contains('\n') {
            "\n"
        } else {
            " "
        };
        return format!("{prefix_text}{sep}{suffix_text}");
    }
    let middle_text = middle.join(" ");
    if !prefix_text.is_empty() && !suffix_text.is_empty() && prefix_len == suffix_start_idx {
        let original_gap =
            &page_text[span_tokens[prefix_len - 1].2..span_tokens[suffix_start_idx].1];
        return format!("{prefix_text} {middle_text}{original_gap}{suffix_text}");
    }
    let mut out = String::new();
    if !prefix_text.is_empty() {
        let gap_after_prefix = if prefix_len < span_tokens.len() {
            &page_text[span_tokens[prefix_len - 1].2..span_tokens[prefix_len].1]
        } else {
            " "
        };
        out.push_str(prefix_text);
        out.push_str(gap_after_prefix);
    }
    out.push_str(&middle_text);
    if !suffix_text.is_empty() {
        let gap_before_suffix = if suffix_start_idx > 0 {
            &page_text[span_tokens[suffix_start_idx - 1].2..span_tokens[suffix_start_idx].1]
        } else {
            " "
        };
        out.push_str(gap_before_suffix);
        out.push_str(suffix_text);
    }
    out
}

/// The reviewed page, as copied with line breaks (`reviewLines`): the page text with each edited
/// paragraph's words put in place, keeping untouched lines and original separators.
pub fn lines(page: &Page, paragraphs: &[Paragraph]) -> String {
    if paragraphs.iter().all(|p| p.source == p.text) {
        return page.text.clone();
    }
    // Tokens of the page text with their byte spans.
    let mut tokens: Vec<(&str, usize, usize)> = Vec::new();
    let mut start = None;
    for (index, c) in page.text.char_indices() {
        match (is_space(c), start) {
            (false, None) => start = Some(index),
            (true, Some(s)) => {
                tokens.push((&page.text[s..index], s, index));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        tokens.push((&page.text[s..], s, page.text.len()));
    }
    let Some(aligned) = align_page_words(page.word_map.as_ref(), &tokens, paragraphs)
        .or_else(|| align_edited_paragraphs(&tokens, paragraphs))
    else {
        return paragraphs
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
    };
    let mut edits: Vec<_> = aligned
        .into_iter()
        .filter(|(p, from, to)| p.source != p.text && to > from)
        .collect();
    if edits.is_empty() {
        return page.text.clone();
    }
    edits.sort_by_key(|&(_, from, _)| from);
    let mut out = String::new();
    let mut at = 0;
    for (paragraph, from, to) in edits {
        let (span_start, span_end) = (tokens[from].1, tokens[to - 1].2);
        out.push_str(page_text_slice(&page.text, at, span_start));
        out.push_str(&format_edited_span(
            &page.text,
            &tokens[from..to],
            paragraph,
        ));
        at = span_end;
    }
    out.push_str(&page.text[at..]);
    out
}

fn page_text_slice(text: &str, from: usize, to: usize) -> &str {
    text.get(from..to).unwrap_or("")
}

/// `reviewedPage`: the page as the draft has it, for DOCX. Each paragraph that still stands where
/// the page put it takes its reviewed text, and a direction the reader chose overrides the automatic one.
pub fn reviewed_page(page: &Page, paragraphs: &[Paragraph]) -> super::docx::DocxPage {
    let mut directions = super::docx::Directions::new();
    let mut cursor = 0;
    let mut review = |texts: &[String],
                      key: (usize, usize),
                      kind: &mut Option<Kind>|
     -> Vec<String> {
        texts
            .iter()
            .enumerate()
            .map(|(index, source)| {
                let paragraph = paragraphs.get(cursor);
                cursor += 1;
                match paragraph {
                    Some(p) if p.source == *source => {
                        // Preserve the running style without treating a reader's
                        // correction as a disposable folio or repeated title.
                        if p.text != p.source && matches!(kind, Some(Kind::Header | Kind::Footer)) {
                            *kind = Some(Kind::Aside);
                        }
                        if p.direction != Choice::Auto {
                            directions
                                .entry(key)
                                .or_default()
                                .insert(index, p.direction == Choice::Rtl);
                        }
                        join_lines(&p.text)
                    }
                    _ => source.clone(),
                }
            })
            .collect()
    };
    let mut layout = page_layout(page);
    for (r, region) in layout.regions.iter_mut().enumerate() {
        match &mut region.table {
            Some(table) => {
                for (c, cell) in table.cells.iter_mut().enumerate() {
                    cell.paragraphs = review(&cell.paragraphs, (r, c), &mut region.kind);
                }
            }
            None => {
                for (c, column) in region.columns.iter_mut().enumerate() {
                    *column = review(column, (r, c), &mut region.kind);
                }
            }
        }
    }
    super::docx::DocxPage {
        text: paragraphs
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        layout: Some(layout),
        number: Some(page.number),
        directions,
    }
}

/// The draft of one page: its paragraphs and an undo of at most 100 changes (`useTextReview`).
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub paragraphs: Vec<Paragraph>,
    pub regions: Vec<ReviewRegion>,
    pub undo: Vec<(usize, String, Choice)>,
    pub redo: Vec<(usize, String, Choice)>,
}

impl Draft {
    pub fn new(page: &Page) -> Self {
        let (paragraphs, regions) = review_layout(page);
        Self {
            paragraphs,
            regions,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    fn set(&mut self, (index, text, direction): (usize, String, Choice), back: bool) -> bool {
        let Some(paragraph) = self.paragraphs.get_mut(index) else {
            return false;
        };
        if paragraph.text == text && paragraph.direction == direction {
            return false;
        }
        let stack = if back { &mut self.redo } else { &mut self.undo };
        stack.push((index, paragraph.text.clone(), paragraph.direction));
        if stack.len() > 100 {
            stack.remove(0);
        }
        paragraph.text = text;
        paragraph.direction = direction;
        true
    }

    pub fn edit(&mut self, index: usize, text: String, direction: Choice) {
        if self.set((index, text, direction), false) {
            self.redo.clear();
        }
    }

    /// Undo (`back`) or Redo of the draft.
    pub fn step(&mut self, back: bool) {
        let next = if back {
            self.undo.pop()
        } else {
            self.redo.pop()
        };
        if let Some(next) = next {
            self.set(next, back);
        }
    }

    /// Whether an export reads this draft instead of the page (`snapshot`).
    pub fn changed(&self) -> bool {
        self.paragraphs
            .iter()
            .any(|p| p.source != p.text || p.direction != Choice::Auto)
    }

    pub fn edited(&self) -> bool {
        self.paragraphs.iter().any(|p| p.source != p.text)
    }
}

const DELETED_DRAFTS_KEPT: usize = 32;

#[derive(Clone, Debug)]
struct StoredDraft {
    source: Arc<Page>,
    draft: Arc<Draft>,
    pending: bool,
}

impl StoredDraft {
    fn matches(&self, page: &Page) -> bool {
        std::ptr::eq(self.source.as_ref(), page)
            || (self.source.digest == page.digest
                && self.source.text == page.text
                && self.source.layout == page.layout
                && self.source.word_map == page.word_map)
    }
}

/// Only the original page and the reader's choices cross a restart. Derive region
/// indices again instead of trusting stored indices or retaining a typing history.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SavedPage {
    source: Page,
    paragraphs: Vec<(String, Choice)>,
}

type Pages = BTreeMap<u32, Arc<StoredDraft>>;

/// The document's review drafts, keyed by 1-based physical page ordinal so structural page moves
/// follow their page rather than reusing an ordinal for another page.
#[derive(Clone, Default)]
pub struct Drafts {
    pages: Pages,
    deleted: Vec<(u64, Pages)>,
    unmapped: Vec<Arc<StoredDraft>>,
    generation: u64,
}

impl Drafts {
    /// The one applicability check shared by Text Review, Apply, and Word export: a draft applies
    /// only to its own page ordinal when the page text, layout, and word map still match.
    pub fn applicable(&self, page: &Page) -> Option<&Draft> {
        let stored = self.pages.get(&page.number)?;
        stored.matches(page).then_some(stored.draft.as_ref())
    }

    /// Shared handle to an applicable draft, avoiding a full-page clone on renders and resizes.
    pub fn applicable_shared(&self, page: &Page) -> Option<Arc<Draft>> {
        let stored = self.pages.get(&page.number)?;
        stored.matches(page).then(|| Arc::clone(&stored.draft))
    }

    #[cfg(test)]
    pub fn get(&self, page: &Page) -> Draft {
        self.applicable(page)
            .cloned()
            .unwrap_or_else(|| Draft::new(page))
    }

    /// Word-level PDF correction for `page`, gated on `applicable` so Apply and DOCX export share
    /// the same page-ownership rule.
    pub fn correction(&self, page: &Page) -> Option<Value> {
        self.applicable(page)
            .and_then(|draft| correction(page, &draft.paragraphs))
    }

    /// Every draft, for an export that runs off the interface thread.
    pub fn snapshot(&self) -> Self {
        self.clone()
    }

    pub(crate) fn conflict(&self, page: &Page) -> Option<&Arc<Draft>> {
        self.retained(page.number, Some(page))
    }

    pub(crate) fn retained(&self, number: u32, current: Option<&Page>) -> Option<&Arc<Draft>> {
        let stored = self.pages.get(&number)?;
        (stored.pending && !current.is_some_and(|page| stored.matches(page)))
            .then_some(&stored.draft)
    }

    pub(crate) fn discard_previous(&mut self, number: u32, expected: &Arc<Draft>) -> bool {
        if !self
            .retained(number, None)
            .is_some_and(|draft| Arc::ptr_eq(draft, expected))
        {
            return false;
        }
        self.pages.remove(&number);
        self.generation += 1;
        true
    }

    pub fn put(&mut self, page: &Page, draft: Draft) {
        if self.conflict(page).is_some() {
            return;
        }
        self.replace(page, draft);
    }

    fn replace(&mut self, page: &Page, draft: Draft) {
        self.generation += 1;
        let pending = draft.changed();
        self.pages.insert(
            page.number,
            Arc::new(StoredDraft {
                source: Arc::new(page.clone()),
                draft: Arc::new(draft),
                pending,
            }),
        );
    }

    /// Updates an existing applicable draft in place (copy-on-write when a snapshot shares it),
    /// or seeds one from a shared `page` and its unmodified `base` draft without re-cloning the
    /// page text, layout, or word map. An accepted edit advances `generation` and refreshes `pending`.
    pub fn edit_shared(
        &mut self,
        page: &Arc<Page>,
        base: &Arc<Draft>,
        change: impl FnOnce(&mut Draft),
    ) -> bool {
        if self.conflict(page).is_some() {
            return false;
        }
        self.generation += 1;
        if let Some(entry) = self.pages.get_mut(&page.number)
            && entry.matches(page)
        {
            let stored = Arc::make_mut(entry);
            let draft = Arc::make_mut(&mut stored.draft);
            change(draft);
            stored.pending = draft.changed();
            return true;
        }
        let mut draft = (**base).clone();
        change(&mut draft);
        let pending = draft.changed();
        self.pages.insert(
            page.number,
            Arc::new(StoredDraft {
                source: Arc::clone(page),
                draft: Arc::new(draft),
                pending,
            }),
        );
        true
    }

    pub fn pending(&self) -> Option<u64> {
        self.pages
            .values()
            .any(|entry| entry.pending)
            .then_some(self.generation)
    }

    pub(crate) fn page_indices(&self) -> impl Iterator<Item = u32> + '_ {
        self.pages
            .iter()
            .filter(|(_, entry)| entry.pending)
            .map(|(number, _)| number - 1)
    }

    pub(crate) fn records(&self) -> Vec<SavedPage> {
        self.pages
            .iter()
            .filter(|(_, entry)| entry.pending)
            .map(|(&number, entry)| SavedPage {
                source: Page {
                    number,
                    ..(*entry.source).clone()
                },
                paragraphs: entry
                    .draft
                    .paragraphs
                    .iter()
                    .map(|p| (p.text.clone(), p.direction))
                    .collect(),
            })
            .collect()
    }

    pub(crate) fn restore_page(&mut self, value: &Value) -> Option<()> {
        let SavedPage { source, paragraphs } = SavedPage::deserialize(value).ok()?;
        if source.number == 0 || self.pages.contains_key(&source.number) {
            return None;
        }
        let mut draft = Draft::new(&source);
        if draft.paragraphs.len() != paragraphs.len() {
            return None;
        }
        for (paragraph, (text, direction)) in draft.paragraphs.iter_mut().zip(paragraphs) {
            paragraph.text = text;
            paragraph.direction = direction;
        }
        self.put(&source, draft);
        Some(())
    }

    /// Remaps pending drafts across a page-structure change or its Undo/Redo using the same page
    /// map and file checkpoint that Scan Cleanup receives. When the map is unknown, pending drafts
    /// are kept in memory without being applied to or exported for any page.
    pub fn moved(&mut self, map: Option<&PageMap>, checkpoint: Option<u64>) {
        self.generation += 1;
        let Some(map) = map else {
            self.unmapped
                .extend(std::mem::take(&mut self.pages).into_values());
            return;
        };
        let mut restored = checkpoint.and_then(|key| {
            let idx = self.deleted.iter().position(|(k, _)| *k == key)?;
            Some(self.deleted.remove(idx).1)
        });
        let mut previous = std::mem::take(&mut self.pages);
        let mut survived = vec![false; map.previous_count() as usize];
        let mut next = BTreeMap::new();
        for (page, slot) in (1u32..).zip(map.slots()) {
            match slot {
                Slot::From(old) => {
                    if let Some(flag) = survived.get_mut(*old as usize) {
                        *flag = true;
                    }
                    if let Some(entry) = previous.remove(&(old + 1)) {
                        next.insert(page, entry);
                    }
                }
                Slot::Inserted => {
                    if let Some(entry) = restored.as_mut().and_then(|r| r.remove(&page)) {
                        next.insert(page, entry);
                    }
                }
            }
        }
        let mut dropped = BTreeMap::new();
        for (old_idx, &kept) in survived.iter().enumerate() {
            if !kept {
                let old_page = old_idx as u32 + 1;
                if let Some(entry) = previous.remove(&old_page) {
                    dropped.insert(old_page, entry);
                }
            }
        }
        self.unmapped.extend(previous.into_values());
        if let Some(key) = checkpoint
            && !dropped.is_empty()
        {
            self.deleted.push((key, dropped));
            while self.deleted.len() > DELETED_DRAFTS_KEPT {
                self.deleted.remove(0);
            }
        } else if !dropped.is_empty() {
            self.unmapped.extend(dropped.into_values());
        }
        self.pages = next;
    }

    #[cfg(test)]
    pub(crate) fn retained_unmapped_count(&self) -> usize {
        self.unmapped.len()
    }

    /// Prepare the checkpoint for the corrected bytes on the worker. Apply writes only
    /// the words. Explicit paragraph directions still belong to Review and Word export.
    pub(crate) fn applied(
        &mut self,
        page: &Page,
        read: impl FnOnce() -> Result<super::catalog::Read, crate::engine::Error>,
    ) -> Result<(), crate::engine::Error> {
        let mismatch = || {
            crate::engine::Error::new("correction", "The corrected paragraph could not be matched")
        };
        let previous = self.applicable(page).ok_or_else(mismatch)?;
        if previous
            .paragraphs
            .iter()
            .all(|p| p.direction == Choice::Auto)
        {
            self.pages.remove(&page.number);
            self.generation += 1;
            return Ok(());
        }
        let super::catalog::Read::Page(updated) = read()? else {
            return Err(mismatch());
        };
        if updated.number != page.number {
            return Err(mismatch());
        }
        let mut next = Draft::new(&updated);
        // Re-reading can reverse a table after a single letter changes.
        // Apply preserves stored word ordinals, not traversal positions.
        // A layer without layout has no ordinals, and its paragraphs keep their places.
        let place = |page: &Page, id: usize| match &page.word_map {
            Some(map) => map.get(id).cloned().map(Ok),
            None => Some(Err(id)),
        };
        let mut positions = BTreeMap::new();
        for paragraph in &next.paragraphs {
            let words = place(&updated, paragraph.id).ok_or_else(mismatch)?;
            positions
                .entry((words, paragraph.source.as_str()))
                .and_modify(|slot| *slot = None)
                .or_insert(Some(paragraph.id));
        }
        let mut directions = Vec::new();
        for edited in previous
            .paragraphs
            .iter()
            .filter(|p| p.direction != Choice::Auto)
        {
            let words = place(page, edited.id).ok_or_else(mismatch)?;
            let id = positions
                .remove(&(words, edited.text.as_str()))
                .flatten()
                .ok_or_else(mismatch)?;
            directions.push((id, edited.direction));
        }
        for (id, direction) in directions {
            let paragraph = next.paragraphs.get_mut(id).ok_or_else(mismatch)?;
            paragraph.direction = direction;
        }
        self.replace(&updated, next);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn sequential_word_map(layout: &Layout) -> layout::WordMap {
        let mut next = 0usize;
        let mut map = Vec::new();
        for region in &layout.regions {
            let mut push = |paragraphs: &[String]| {
                for paragraph in paragraphs {
                    let count = words(paragraph).len();
                    map.push((next..next + count).map(Some).collect());
                    next += count;
                }
            };
            match &region.table {
                Some(table) => {
                    for cell in &table.cells {
                        push(&cell.paragraphs);
                    }
                }
                None => {
                    for column in &region.columns {
                        push(column);
                    }
                }
            }
        }
        map
    }

    fn page(text: &str, layout: Option<Layout>) -> Page {
        let word_map = layout.as_ref().map(sequential_word_map);
        Page {
            incomplete: false,
            number: 2,
            text: text.to_owned(),
            layout,
            word_map,
            digest: "d".into(),
        }
    }

    fn one_column(paragraphs: &[&str]) -> Layout {
        Layout {
            regions: vec![Region {
                columns: vec![paragraphs.iter().map(|p| (*p).to_owned()).collect()],
                direction: Direction::Ltr,
                kind: None,
                heading_level: None,
                table: None,
            }],
        }
    }

    #[test]
    fn joins_lines_as_join_text_lines() {
        assert_eq!(join_lines("a hyph-\n  enated  \nword"), "a hyphenated word");
        assert_eq!(join_lines("one\n\ntwo"), "one\n\ntwo");
        // Recorded from the TypeScript regular expressions.
        assert_eq!(join_lines("x\n \ny"), "x\n  y");
        assert_eq!(join_lines("a\r\nb"), "a b");
        assert_eq!(split_blank_lines("a\n \n\n b\nc"), ["a", " b\nc"]);
        assert_eq!(
            join_lines(
                "Up-
Per"
            ),
            "Up- Per",
            "an upper-case continuation keeps its hyphen"
        );
    }

    #[test]
    fn a_word_for_word_edit_is_a_correction_and_other_edits_are_not() {
        let text = "Helo World\nEnglish Test 123";
        let reviewed = page(text, Some(one_column(&["Helo World", "English Test 123"])));
        let mut draft = Draft::new(&reviewed);
        draft.edit(0, "Hello World".into(), Choice::Auto);
        assert_eq!(
            correction(&reviewed, &draft.paragraphs),
            Some(
                json!({"pageIndex": 1, "words": [{"index": 0, "before": "Helo", "after": "Hello"}]})
            )
        );
        assert_eq!(
            lines(&reviewed, &draft.paragraphs),
            "Hello World\nEnglish Test 123"
        );
        draft.edit(1, "English Test 1 2 3".into(), Choice::Auto);
        assert_eq!(
            correction(&reviewed, &draft.paragraphs),
            None,
            "words added: export only"
        );
        // No layer layout: a page read from born-digital text has nothing to correct.
        assert_eq!(correction(&page(text, None), &draft.paragraphs), None);
    }

    #[test]
    fn drafts_undo_and_carry_directions_across_a_correction() {
        let reviewed = page("one two", Some(one_column(&["one two"])));
        let mut drafts = Drafts::default();
        let mut draft = drafts.get(&reviewed);
        draft.edit(0, "one too".into(), Choice::Rtl);
        draft.step(true);
        assert_eq!(draft.paragraphs[0].text, "one two");
        draft.step(false);
        assert_eq!(draft.paragraphs[0].text, "one too");
        drafts.put(&reviewed, draft);
        let updated_layout = one_column(&["one too"]);
        let updated = Page {
            text: "one too".into(),
            word_map: Some(sequential_word_map(&updated_layout)),
            layout: Some(updated_layout),
            digest: "e".into(),
            ..reviewed.clone()
        };
        // An unrecognizable result cannot erase the choices in the old draft.
        assert!(
            drafts
                .applied(&reviewed, || Ok(crate::ocr::catalog::Read::Page(
                    reviewed.clone()
                )))
                .is_err()
        );
        assert!(drafts.correction(&reviewed).is_some());
        drafts
            .applied(&reviewed, || {
                Ok(crate::ocr::catalog::Read::Page(updated.clone()))
            })
            .unwrap();
        assert_eq!(drafts.get(&updated).paragraphs[0].direction, Choice::Rtl);
        assert!(drafts.correction(&updated).is_none());
        assert!(drafts.pending().is_some());
        assert!(drafts.applicable(&reviewed).is_none());
    }

    #[test]
    fn paragraph_direction_follows_resolve_docx_paragraph_direction() {
        assert!(paragraph_rtl("שלום עולם", false));
        assert!(!paragraph_rtl("hello", false));
        assert!(
            paragraph_rtl("AB שלום עולם רב", false),
            "a short label before Hebrew"
        );
        assert!(
            paragraph_rtl("Ms ܫܠܡܐ ܥܠܝܟܘܢ ܐܚܝ ܚܒܝܒܐ", false),
            "Latin sigla before Syriac"
        );
        assert!(!paragraph_rtl("123", true), "no letters");
    }

    #[test]
    fn page_text_without_a_layout_splits_at_blank_lines() {
        let (paragraphs, regions) = review_layout(&page("first para\nline two\n\n second", None));
        assert_eq!(
            paragraphs
                .iter()
                .map(|p| p.source.as_str())
                .collect::<Vec<_>>(),
            ["first para\nline two", " second"]
        );
        assert_eq!(regions.len(), 1);
    }

    #[test]
    fn copy_lines_preserves_untouched_line_breaks_on_insert_delete_and_partial_layout() {
        // Word insertion inside a multiline paragraph preserves line breaks around untouched words.
        let text = "Alpha beta\ngamma delta\n\nSecond line\nstays intact";
        let reviewed = page(
            text,
            Some(one_column(&[
                "Alpha beta gamma delta",
                "Second line stays intact",
            ])),
        );
        let mut draft = Draft::new(&reviewed);
        draft.edit(0, "Alpha beta EXTRA gamma delta".into(), Choice::Auto);
        assert_eq!(
            lines(&reviewed, &draft.paragraphs),
            "Alpha beta EXTRA\ngamma delta\n\nSecond line\nstays intact"
        );

        // Word deletion preserves newline separator when the deleted span crossed a newline.
        draft.edit(0, "Alpha delta".into(), Choice::Auto);
        assert_eq!(
            lines(&reviewed, &draft.paragraphs),
            "Alpha\ndelta\n\nSecond line\nstays intact"
        );

        // Partial layout (header omitted from layout) still aligns uniquely matched edited paragraph
        // and preserves the untouched header and footer separators.
        let page_with_header = page(
            "HEADER 42\n\nFirst body\nline two\n\nFOOTER",
            Some(one_column(&["First body line two"])),
        );
        let mut partial = Draft::new(&page_with_header);
        partial.edit(0, "First corrected body line two".into(), Choice::Auto);
        assert_eq!(
            lines(&page_with_header, &partial.paragraphs),
            "HEADER 42\n\nFirst corrected body\nline two\n\nFOOTER"
        );
    }

    fn ocr_line(block: u32, text: &str, left: f64, right: f64, baseline: f64) -> layout::Line {
        layout::Line {
            block,
            text: text.to_owned(),
            left,
            right,
            baseline,
            size: 12.0,
            role: None,
            heading_level: None,
            paragraph_break: None,
            table_cell: None,
        }
    }

    fn ocr_page(lines: &[layout::Line]) -> Page {
        let super::super::catalog::Read::Page(page) =
            super::super::catalog::from_evb_ocr_lines(1, lines)
        else {
            panic!("expected a non-empty OCR page");
        };
        page
    }

    /// Identical amounts, LTR endpoints. Correcting the sole Latin letter
    /// makes the table read right first without moving any stored word.
    pub(crate) fn ledger(right_first: bool, amount: &str) -> Page {
        let mut lines = Vec::new();
        for (row, values) in [["12", "12"], [amount, "ספר"]].into_iter().enumerate() {
            for col in if right_first { [1, 0] } else { [0, 1] } {
                let x = 100.0 + 200.0 * col as f64;
                let mut line = ocr_line(
                    lines.len() as u32,
                    values[col],
                    x,
                    x + 40.0,
                    700.0 - row as f64 * 50.0,
                );
                line.role = Some(layout::Role::Table);
                line.table_cell = Some(layout::TableCell {
                    table_id: 0,
                    row: row as u32,
                    col: col as u32,
                    row_span: None,
                    col_span: None,
                });
                lines.push(line);
            }
        }
        ocr_page(&lines)
    }

    #[test]
    fn word_keeps_manual_direction_on_the_same_cell_when_apply_reorders_the_table() {
        let page = ledger(false, "1O");
        let updated = ledger(false, "10");
        let mut drafts = Drafts::default();
        let mut draft = drafts.get(&page);
        draft.edit(0, "12".into(), Choice::Rtl);
        draft.edit(2, "10".into(), Choice::Auto);
        drafts.put(&page, draft);
        assert_eq!(drafts.correction(&page).unwrap()["words"][0]["index"], 2);
        drafts
            .applied(&page, || {
                Ok(crate::ocr::catalog::Read::Page(updated.clone()))
            })
            .unwrap();

        let reopened = drafts.get(&updated);
        let mut xml = crate::ocr::docx::DocumentXml::new(false);
        let word = xml.page(&reviewed_page(&updated, &reopened.paragraphs)) + &xml.end();
        let mut cells = word.split("<w:tc>").skip(1);
        for rtl in [true, false] {
            let cell = cells.next().unwrap().split_once("</w:tc>").unwrap().0;
            assert!(cell.contains("12"));
            assert_eq!(cell.contains("<w:bidi/>"), rtl, "{cell}");
        }
    }

    #[test]
    fn line_copy_edits_the_same_reordered_cell_as_apply() {
        let cell = |col, text| {
            let x = 20.0 + f64::from(col) * 180.0;
            let mut line = ocr_line(1 - col, text, x, x + 120.0, 200.0);
            line.role = Some(layout::Role::Table);
            line.table_cell = Some(layout::TableCell {
                table_id: 0,
                row: 0,
                col,
                row_span: None,
                col_span: None,
            });
            line
        };
        for right in ["Unit  12", "Unit  13"] {
            let page = ocr_page(&[cell(1, right), cell(0, "Unit 12")]);
            let mut draft = Draft::new(&page);
            draft.edit(0, "Unit 14".into(), Choice::Auto);
            assert_eq!(
                correction(&page, &draft.paragraphs),
                Some(json!({
                    "pageIndex": 0, "words": [{"index": 3, "before": "12", "after": "14"}]
                }))
            );
            assert_eq!(lines(&page, &draft.paragraphs), format!("{right}\nUnit 14"));
        }
    }

    #[test]
    fn word_export_keeps_corrected_years_and_skips_untouched_folios() {
        for header in [true, false] {
            let mut top = ocr_line(0, if header { "2O26" } else { "iv" }, 20., 120., 260.);
            top.role = Some(layout::Role::Header);
            let mut bottom = ocr_line(2, if header { "iv" } else { "2O26" }, 20., 120., 40.);
            bottom.role = Some(layout::Role::Footer);
            let page = ocr_page(&[top, ocr_line(1, "Body text.", 20., 240., 160.), bottom]);
            let mut draft = Draft::new(&page);
            let year = draft
                .paragraphs
                .iter()
                .position(|p| p.source == "2O26")
                .unwrap();
            draft.edit(year, "2026".into(), Choice::Auto);
            let mut xml = crate::ocr::docx::DocumentXml::new(false);
            let body = xml.page(&reviewed_page(&page, &draft.paragraphs)) + &xml.end();
            assert!(body.contains("Body text."));
            assert!(!body.contains(">iv<"));
            assert_eq!(body.matches("2026").count(), 1, "{body}");
        }
    }

    #[test]
    fn correction_uses_original_stored_word_indices_across_line_end_hyphens() {
        // 1. Two equal neighbours after a line-end hyphen: editing only the second `12` must
        // target stored word 7 (not 6).
        let equal = ocr_page(&[
            ocr_line(0, "Two years of well-", 20.0, 200.0, 200.0),
            ocr_line(0, "known amounts 12 12", 20.0, 200.0, 180.0),
        ]);
        let mut draft = Draft::new(&equal);
        assert_eq!(
            draft.paragraphs[0].source,
            "Two years of wellknown amounts 12 12"
        );
        draft.edit(
            0,
            "Two years of wellknown amounts 12 13".into(),
            Choice::Auto,
        );
        assert_eq!(
            correction(&equal, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 7, "before": "12", "after": "13"}]})),
            "two equal neighbours after hyphen must target stored word 7"
        );

        // 2. Unequal neighbours after a line-end hyphen: editing `12` must target stored word 7.
        let unequal = ocr_page(&[
            ocr_line(0, "Two years of well-", 20.0, 200.0, 200.0),
            ocr_line(0, "known amounts 11 12", 20.0, 200.0, 180.0),
        ]);
        let mut draft = Draft::new(&unequal);
        draft.edit(
            0,
            "Two years of wellknown amounts 11 13".into(),
            Choice::Auto,
        );
        assert_eq!(
            correction(&unequal, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 7, "before": "12", "after": "13"}]})),
            "unequal neighbours after hyphen must target stored word 7"
        );

        // 3. Hyphen on an earlier paragraph (and inside an earlier heading).
        let earlier_para = ocr_page(&[
            ocr_line(0, "well-", 20.0, 200.0, 220.0),
            ocr_line(0, "known", 20.0, 200.0, 200.0),
            ocr_line(1, "Amounts 12 12", 20.0, 200.0, 160.0),
        ]);
        let mut draft = Draft::new(&earlier_para);
        assert_eq!(draft.paragraphs.len(), 2);
        draft.edit(1, "Amounts 12 13".into(), Choice::Auto);
        assert_eq!(
            correction(&earlier_para, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 4, "before": "12", "after": "13"}]})),
            "hyphen on earlier paragraph must not shift later paragraph indices"
        );

        let mut heading_line_0 = ocr_line(0, "Intro-", 20.0, 200.0, 220.0);
        heading_line_0.role = Some(layout::Role::Heading);
        let mut heading_line_1 = ocr_line(0, "duction", 20.0, 200.0, 200.0);
        heading_line_1.role = Some(layout::Role::Heading);
        let heading_page = ocr_page(&[
            heading_line_0,
            heading_line_1,
            ocr_line(1, "Alpha 12 12", 20.0, 200.0, 160.0),
        ]);
        let mut draft = Draft::new(&heading_page);
        draft.edit(1, "Alpha 12 13".into(), Choice::Auto);
        assert_eq!(
            correction(&heading_page, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 4, "before": "12", "after": "13"}]})),
            "hyphen inside heading must not shift later body indices"
        );

        // 4. Editing a hyphen-joined word itself must be refused (export-only), never guessed.
        let mut draft = Draft::new(&equal);
        draft.edit(
            0,
            "Two years of well-known amounts 12 12".into(),
            Choice::Auto,
        );
        assert_eq!(
            correction(&equal, &draft.paragraphs),
            None,
            "editing hyphen-joined word must be refused"
        );
        let mut draft = Draft::new(&heading_page);
        draft.edit(0, "Intro-duction".into(), Choice::Auto);
        assert_eq!(
            correction(&heading_page, &draft.paragraphs),
            None,
            "editing hyphen-joined heading word must be refused"
        );

        // 5. Control: no hyphen.
        let no_hyphen = ocr_page(&[
            ocr_line(0, "Two years of well", 20.0, 200.0, 200.0),
            ocr_line(0, "known amounts 12 12", 20.0, 200.0, 180.0),
        ]);
        let mut draft = Draft::new(&no_hyphen);
        draft.edit(
            0,
            "Two years of well known amounts 12 13".into(),
            Choice::Auto,
        );
        assert_eq!(
            correction(&no_hyphen, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 7, "before": "12", "after": "13"}]})),
            "no-hyphen control must target stored word 7"
        );
    }

    #[test]
    fn correction_handles_search_only_normalizations_reordering_and_split_words() {
        // Uppercase after hyphen: search normalization removes `-\n`, layout keeps two words.
        let upper = ocr_page(&[
            ocr_line(0, "Well-", 20.0, 200.0, 200.0),
            ocr_line(0, "Known 12 12", 20.0, 200.0, 180.0),
        ]);
        let mut draft = Draft::new(&upper);
        draft.edit(0, "Well- Known 12 13".into(), Choice::Auto);
        assert_eq!(
            correction(&upper, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 3, "before": "12", "after": "13"}]})),
        );

        // Soft hyphen or bidi format character stripped by `ocr_lines_text` must not break or shift
        // stored word indices.
        let soft = ocr_page(&[ocr_line(
            0,
            "co\u{00ad}op \u{200f}12 12",
            20.0,
            200.0,
            200.0,
        )]);
        let mut draft = Draft::new(&soft);
        draft.edit(0, "co\u{00ad}op \u{200f}12 13".into(), Choice::Auto);
        assert_eq!(
            correction(&soft, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 2, "before": "12", "after": "13"}]})),
        );

        // Repeated-segment text truncated by `ocr_lines_text`'s `collapse_repeated`: editing a word
        // in the third copy still targets its exact stored index.
        let chunk = "Archive register line with fifty five characters ok.";
        let repeated = ocr_page(&[
            ocr_line(0, chunk, 20.0, 300.0, 240.0),
            ocr_line(1, chunk, 20.0, 300.0, 200.0),
            ocr_line(2, chunk, 20.0, 300.0, 160.0),
        ]);
        let mut draft = Draft::new(&repeated);
        assert_eq!(draft.paragraphs.len(), 3);
        draft.edit(
            2,
            "Archive register line with fifty five characters no.".into(),
            Choice::Auto,
        );
        assert_eq!(
            correction(&repeated, &draft.paragraphs),
            Some(
                json!({"pageIndex": 0, "words": [{"index": 23, "before": "ok.", "after": "no."}]})
            ),
        );

        // Reordered table cells: stored order is cell (0,1) then (0,0), layout sorts by (row, col).
        let mut right_cell = ocr_line(0, "Second 12", 200.0, 320.0, 200.0);
        right_cell.role = Some(layout::Role::Table);
        right_cell.table_cell = Some(layout::TableCell {
            table_id: 0,
            row: 0,
            col: 1,
            row_span: None,
            col_span: None,
        });
        let mut left_cell = ocr_line(1, "First 12", 20.0, 140.0, 200.0);
        left_cell.role = Some(layout::Role::Table);
        left_cell.table_cell = Some(layout::TableCell {
            table_id: 0,
            row: 0,
            col: 0,
            row_span: None,
            col_span: None,
        });
        let table = ocr_page(&[right_cell.clone(), left_cell.clone()]);
        let mut draft = Draft::new(&table);
        // Layout puts col 0 ("First 12") at paragraph 0 and col 1 ("Second 12") at paragraph 1.
        draft.edit(0, "First 14".into(), Choice::Auto);
        draft.edit(1, "Second 13".into(), Choice::Auto);
        assert_eq!(
            correction(&table, &draft.paragraphs),
            Some(json!({
                "pageIndex": 0,
                "words": [
                    {"index": 1, "before": "12", "after": "13"},
                    {"index": 3, "before": "12", "after": "14"},
                ]
            })),
            "reordered table edits must use original stored indices sorted ascending"
        );

        // A bilingual ledger still starts on the left.
        right_cell.text = "ספר 12".into();
        let mixed = ocr_page(&[right_cell.clone(), left_cell.clone()]);
        let mut draft = Draft::new(&mixed);
        draft.edit(1, "ספר 14".into(), Choice::Auto);
        assert_eq!(
            correction(&mixed, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 1, "before": "12", "after": "14"}]}))
        );

        // The second logical value in Hebrew is the physically left one.
        left_cell.text = "דף 12".into();
        let table = ocr_page(&[right_cell, left_cell]);
        let mut draft = Draft::new(&table);
        draft.edit(1, "דף 14".into(), Choice::Auto);
        assert_eq!(
            correction(&table, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 3, "before": "12", "after": "14"}]}))
        );

        // BOM splitting one stored word into two review tokens: editing the split line is refused,
        // while a later line still keeps its original stored index.
        let bom_split = ocr_page(&[
            ocr_line(0, "a\u{feff}b ok", 20.0, 200.0, 200.0),
            ocr_line(1, "Next 12 12", 20.0, 200.0, 160.0),
        ]);
        let mut draft = Draft::new(&bom_split);
        draft.edit(0, "x\u{feff}b ok".into(), Choice::Auto);
        assert_eq!(correction(&bom_split, &draft.paragraphs), None);
        let mut draft = Draft::new(&bom_split);
        draft.edit(1, "Next 12 13".into(), Choice::Auto);
        assert_eq!(
            correction(&bom_split, &draft.paragraphs),
            Some(json!({"pageIndex": 0, "words": [{"index": 4, "before": "12", "after": "13"}]})),
        );
    }

    fn ocr_page_numbered(number: u32, lines: &[layout::Line]) -> Page {
        match crate::ocr::catalog::from_evb_ocr_lines(number, lines) {
            crate::ocr::catalog::Read::Page(page) => page,
            _ => panic!("expected review page"),
        }
    }

    #[test]
    fn recognition_cannot_overwrite_a_recoverable_correction() {
        let original = ocr_page_numbered(1, &[ocr_line(0, "Hello world", 20., 200., 200.)]);
        let new = Arc::new(ocr_page_numbered(
            1,
            &[ocr_line(0, "New text", 20., 200., 200.)],
        ));
        let mut drafts = Drafts::default();
        let mut edited = Draft::new(&original);
        edited.edit(0, "Fixed world".into(), Choice::Auto);
        drafts.put(&original, edited);
        let generation = drafts.pending();
        for shared in [false, true] {
            let mut pane = drafts.snapshot();
            if shared {
                pane.edit_shared(&new, &Arc::new(Draft::new(&new)), |draft| {
                    draft.edit(0, "Other text".into(), Choice::Auto);
                });
            } else {
                pane.put(&new, Draft::new(&new));
            }
            assert_eq!(pane.pending(), generation);
            let mut restored = Drafts::default();
            restored
                .restore_page(&serde_json::to_value(&pane.records()[0]).unwrap())
                .unwrap();
            assert!(restored.correction(&new).is_none());
            assert_eq!(
                crate::output::docx::to_docx(&new, &restored).text,
                "New text"
            );
            assert_eq!(restored.get(&original).paragraphs[0].text, "Fixed world");
        }
    }

    #[test]
    fn discard_requires_the_same_correction_on_that_page() {
        let mut drafts = Drafts::default();
        let original = page("First", None);
        let mut other = original.clone();
        other.number += 1;
        for source in [&original, &other] {
            let mut draft = Draft::new(source);
            draft.edit(0, "Fixed".into(), Choice::Auto);
            drafts.put(source, draft);
        }
        let mut new = page("Second", None);
        let old = drafts.conflict(&new).unwrap().clone();
        assert!(!drafts.discard_previous(other.number, &old));
        new.incomplete = true;
        assert!(drafts.snapshot().discard_previous(new.number, &old));
        new.incomplete = false;
        assert!(drafts.applied(&new, || unreachable!()).is_err());
        let mut edit = drafts.get(&original);
        edit.edit(0, "Updated".into(), Choice::Auto);
        drafts.put(&original, edit);
        assert!(!drafts.discard_previous(new.number, &old));
        let current = drafts.conflict(&new).unwrap().clone();
        assert_eq!(current.paragraphs[0].text, "Updated");
        assert!(drafts.discard_previous(new.number, &current));
        assert!(!drafts.discard_previous(new.number, &current));
        assert_eq!(drafts.get(&other).paragraphs[0].text, "Fixed");
        let mut edit = drafts.get(&new);
        edit.edit(0, "New edit".into(), Choice::Auto);
        drafts.put(&new, edit);
        assert_eq!(drafts.get(&new).paragraphs[0].text, "New edit");
    }

    #[test]
    fn drafts_follow_page_moves_restore_on_undo_and_refuse_unknown_maps_and_changed_geometry() {
        let line_a = [ocr_line(0, "Hello world", 20.0, 200.0, 200.0)];
        // Two distinct scans with identical OCR text and layout.
        let p1_initial = ocr_page_numbered(1, &line_a);
        let p2_initial = ocr_page_numbered(2, &line_a);

        let mut drafts = Drafts::default();
        let mut edited = Draft::new(&p1_initial);
        edited.edit(0, "Fixed world".into(), Choice::Auto);
        drafts.put(&p1_initial, edited);

        // 1. Swap pages 1 and 2: page 1's draft moves to page 2; new page 1 gets nothing.
        let swap = PageMap::reorder(&[1, 0]).unwrap();
        drafts.moved(Some(&swap), Some(1));
        assert_eq!(
            drafts.correction(&p1_initial),
            None,
            "swapped page at ordinal 1 must not inherit the old page 1 draft"
        );
        assert_eq!(
            crate::output::docx::to_docx(&p1_initial, &drafts).text,
            "Hello world",
            "Word export must not apply old page 1 draft to swapped page 1"
        );
        assert_eq!(
            drafts.correction(&p2_initial),
            Some(json!({
                "pageIndex": 1,
                "words": [{"index": 0, "before": "Hello", "after": "Fixed"}]
            })),
            "moved page at ordinal 2 must keep its draft for Apply"
        );
        assert_eq!(
            crate::output::docx::to_docx(&p2_initial, &drafts).text,
            "Fixed world",
            "Word export must keep the draft on the moved page"
        );

        // Swap back so the draft is on page 1 again.
        drafts.moved(Some(&swap.invert()), Some(1));
        assert!(drafts.correction(&p1_initial).is_some());
        assert!(drafts.correction(&p2_initial).is_none());

        // 2. Delete page 1 while page 2 has identical text: surviving page (now ordinal 1)
        // must never receive the deleted page's draft, and Undo brings it back to page 1.
        let delete = PageMap::delete(2, &[0]).unwrap();
        drafts.moved(Some(&delete), Some(2));
        assert_eq!(drafts.correction(&p1_initial), None);
        assert_eq!(
            crate::output::docx::to_docx(&p1_initial, &drafts).text,
            "Hello world"
        );

        drafts.moved(Some(&delete.invert()), Some(2));
        assert_eq!(
            drafts.correction(&p1_initial),
            Some(json!({
                "pageIndex": 0,
                "words": [{"index": 0, "before": "Hello", "after": "Fixed"}]
            })),
            "Undo of page delete must restore the deleted page's draft"
        );
        assert_eq!(
            crate::output::docx::to_docx(&p1_initial, &drafts).text,
            "Fixed world"
        );
        assert_eq!(drafts.correction(&p2_initial), None);

        // 3. Changed geometry on page 1 (same text, shifted line box): keep draft, refuse Apply and DOCX.
        let shifted = [ocr_line(0, "Hello world", 80.0, 260.0, 140.0)];
        let p1_shifted = ocr_page_numbered(1, &shifted);
        assert_eq!(drafts.correction(&p1_shifted), None);
        assert_eq!(
            crate::output::docx::to_docx(&p1_shifted, &drafts).text,
            "Hello world"
        );
        // Restoring original geometry re-enables the retained draft.
        assert!(drafts.correction(&p1_initial).is_some());

        // 4. Unknown page map: keep the draft in memory, do not apply or export it.
        drafts.moved(None, None);
        assert_eq!(drafts.retained_unmapped_count(), 1);
        assert_eq!(drafts.correction(&p1_initial), None);
        assert_eq!(drafts.correction(&p2_initial), None);
        assert_eq!(
            crate::output::docx::to_docx(&p1_initial, &drafts).text,
            "Hello world"
        );
    }

    #[test]
    fn shared_draft_edits_preserve_snapshot_isolation_generation_pending_and_correction_invariants()
    {
        let mut regions = Vec::with_capacity(502);
        let mut full_text = String::new();
        for i in 0..500usize {
            let line = format!("Note {i} alpha beta");
            full_text.push_str(&line);
            full_text.push('\n');
            regions.push(Region {
                columns: vec![vec![line]],
                direction: Direction::Ltr,
                kind: Some(Kind::Note),
                heading_level: None,
                table: None,
            });
        }
        let page = Arc::new(page(&full_text, Some(Layout { regions })));
        let base = Arc::new(Draft::new(&page));
        let mut drafts = Drafts::default();

        // Unedited page has no correction, no pending generation, and no stored draft.
        assert_eq!(correction(&page, &base.paragraphs), None);
        assert!(drafts.applicable_shared(&page).is_none());
        assert_eq!(drafts.pending(), None);

        // First shared edit seeds a stored draft sharing `page` and advances generation + pending.
        drafts.edit_shared(&page, &base, |draft| {
            draft.edit(499, "Note 499 gamma beta".into(), Choice::Auto);
        });
        let gen1 = drafts
            .pending()
            .expect("first shared edit must mark pending generation");
        assert_eq!(drafts.page_indices().collect::<Vec<_>>(), vec![1]);
        assert_eq!(drafts.records().len(), 1);
        let first_ptr = Arc::as_ptr(&drafts.applicable_shared(&page).unwrap());

        // Subsequent unique edit reuses the Draft allocation in place while bumping generation.
        drafts.edit_shared(&page, &base, |draft| {
            draft.edit(499, "Note 499 delta beta".into(), Choice::Auto);
        });
        let gen2 = drafts
            .pending()
            .expect("second shared edit must keep pending generation");
        assert!(gen2 > gen1, "in-place edit must advance generation");
        let second_shared = drafts.applicable_shared(&page).unwrap();
        assert_eq!(
            Arc::as_ptr(&second_shared),
            first_ptr,
            "in-place edit must reuse the unique Draft allocation"
        );
        assert_eq!(
            correction(&page, &second_shared.paragraphs),
            Some(json!({
                "pageIndex": 1,
                "words": [{"index": 499 * 4 + 2, "before": "alpha", "after": "delta"}]
            }))
        );

        // Snapshot isolation: mutating after `snapshot()` copy-on-writes instead of mutating
        // the exported snapshot, while still bumping generation.
        let snap = drafts.snapshot();
        drop(second_shared);
        drafts.edit_shared(&page, &base, |draft| {
            draft.edit(499, "Note 499 epsilon beta".into(), Choice::Auto);
        });
        let gen3 = drafts.pending().expect("cow edit must stay pending");
        assert!(gen3 > gen2, "cow edit must advance generation");
        assert_eq!(
            snap.applicable(&page).unwrap().paragraphs[499].text,
            "Note 499 delta beta"
        );
        assert_eq!(
            drafts.applicable(&page).unwrap().paragraphs[499].text,
            "Note 499 epsilon beta"
        );

        // Mismatched word_map on an untouched paragraph must still reject correction even when
        // another paragraph is edited.
        let mut broken = (*page).clone();
        broken.word_map.as_mut().unwrap()[0].pop();
        assert_eq!(
            correction(&broken, &drafts.applicable(&page).unwrap().paragraphs),
            None
        );

        // Undoing back to source clears `pending` and `records()` while preserving Redo.
        for _ in 0..3 {
            drafts.edit_shared(&page, &base, |draft| draft.step(true));
        }
        assert_eq!(drafts.pending(), None);
        assert!(drafts.records().is_empty());
        assert_eq!(
            drafts.applicable(&page).unwrap().paragraphs[499].text,
            "Note 499 alpha beta"
        );
    }
}
