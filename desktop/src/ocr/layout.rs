//! How an EVB OCR layer sets its page (`packages/ocr-core/readOcrLayerLayout.ts`): blocks with explicit
//! roles keep their structure, blocks across the gutter run across the page, and blocks either side of
//! it in the same stretch form columns, in reading order. The review panel and DOCX read it (A25, A05).
//! `desktop/tests/fixtures/ocr-layout.json` holds the TypeScript function's answers; this port
//! reproduces every one.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

const MAX_TABLE_ROWS: u32 = 256;
const MAX_TABLE_COLS: u32 = 64;
const ASIDE_MAX_WIDTH_SHARE: f64 = 0.1;
const GUTTER_SLACK_SHARE: f64 = 0.05;
const FULL_WIDTH_MIN_LETTERS: usize = 12;
const EXTENT_MIN_LINES: usize = 3;
const INDENT_SHARE: f64 = 0.6;
const SHORT_LINE_SHARE: f64 = 2.5;
const NEIGHBOURHOOD: usize = 4;
const HEADING_MIN_SIZE_RATIO: f64 = 1.3;
const HEADING_LEVEL1_SIZE_RATIO: f64 = 1.6;
const HEADING_MAX_LINES: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Ltr,
    Rtl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Body,
    Heading,
    Table,
    Note,
    Caption,
    Header,
    Footer,
    Aside,
}

/// What a region is (`DOCUMENT_TEXT_REGION_KINDS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Prose,
    Heading,
    Note,
    Caption,
    Header,
    Footer,
    Aside,
    Table,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableCell {
    pub table_id: u32,
    pub row: u32,
    pub col: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_span: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col_span: Option<u32>,
}

/// One line of an EVB OCR layer (`IPdfOcrLayerLine`), as the engine's `ocrTextVisibility` reads it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub block: u32,
    pub text: String,
    pub left: f64,
    pub right: f64,
    pub baseline: f64,
    pub size: f64,
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub heading_level: Option<u8>,
    #[serde(default)]
    pub paragraph_break: Option<bool>,
    #[serde(default)]
    pub table_cell: Option<TableCell>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cell {
    pub row: u32,
    pub col: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_span: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col_span: Option<u32>,
    pub paragraphs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub rows: u32,
    pub cols: u32,
    pub cells: Vec<Cell>,
}

/// A run of a page's text: columns in reading order, each a list of paragraphs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub columns: Vec<Vec<String>>,
    pub direction: Direction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading_level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<Table>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub regions: Vec<Region>,
}

/// For each paragraph in `Layout` (in `review_layout` order), the original 0-based stored word
/// ordinal in the EVB OCR stream for each whitespace-delimited token, or `None` when a token
/// resulted from merging/splitting stored words (e.g. a line-end hyphen) and cannot be written
/// back to one stored word.
pub type WordMap = Vec<Vec<Option<usize>>>;

/// JavaScript's `\s`: Unicode White_Space without NEL, plus the byte order mark.
pub(crate) fn is_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{0085}') || c == '\u{FEFF}'
}

/// `/\S+/gu`
pub(crate) fn split_words(text: &str) -> Vec<&str> {
    text.split(is_space)
        .filter(|word| !word.is_empty())
        .collect()
}

/// `\p{L}`
pub fn is_letter_char(c: char) -> bool {
    is_letter(c)
}

fn is_letter(c: char) -> bool {
    c.general_category_group() == GeneralCategoryGroup::Letter
}

/// A letter whose Unicode bidi class is right-to-left.
pub fn is_rtl_strong(c: char) -> bool {
    is_letter(c)
        && matches!(
            unicode_bidi::bidi_class(c),
            unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL
        )
}

/// A letter whose Unicode bidi class is left-to-right.
pub fn is_ltr_strong(c: char) -> bool {
    is_letter(c) && unicode_bidi::bidi_class(c) == unicode_bidi::BidiClass::L
}

/// `strongTextDirection`: the direction of the first strongly directional letter.
pub fn strong_direction(text: &str) -> Option<Direction> {
    text.chars().find_map(|c| {
        if is_rtl_strong(c) {
            Some(Direction::Rtl)
        } else if is_ltr_strong(c) {
            Some(Direction::Ltr)
        } else {
            None
        }
    })
}

fn letters(text: &str) -> usize {
    text.chars().filter(|c| is_letter(*c)).count()
}

/// `/\p{L}-$/u`
#[cfg(test)]
pub fn ends_hyphenated(text: &str) -> bool {
    let mut tail = text.chars().rev();
    tail.next() == Some('-') && tail.next().is_some_and(is_letter)
}

/// `/^\p{Ll}/u`
pub fn starts_lowercase(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|c| c.general_category() == GeneralCategory::LowercaseLetter)
}

#[derive(Clone)]
struct LineOf {
    block: u32,
    text: String,
    /// Original stored word ordinal for each `split_words(text.trim())` token.
    words: Vec<Option<usize>>,
    low: f64,
    high: f64,
    baseline: f64,
    size: f64,
    direction: Direction,
    role: Option<Role>,
    heading_level: Option<u8>,
    paragraph_break: Option<bool>,
    table_cell: Option<TableCell>,
}

struct Block {
    lines: Vec<LineOf>,
    low: f64,
    high: f64,
    top: f64,
    bottom: f64,
    role: Option<Role>,
    heading_level: Option<u8>,
    table_cell: Option<TableCell>,
}

fn lines_of(lines: &[Line]) -> Vec<LineOf> {
    let mut next_index = 0usize;
    lines
        .iter()
        .map(|line| {
            let raw: Vec<&str> = line.text.split_whitespace().collect();
            let base = next_index;
            next_index += raw.len();
            let review_tokens = split_words(line.text.trim());
            let words = if review_tokens == raw {
                (base..base + raw.len()).map(Some).collect()
            } else {
                vec![None; review_tokens.len()]
            };
            LineOf {
                block: line.block,
                text: line.text.clone(),
                words,
                low: line.left.min(line.right),
                high: line.left.max(line.right),
                baseline: line.baseline,
                size: line.size,
                direction: if line.left == line.right {
                    strong_direction(&line.text).unwrap_or(Direction::Ltr)
                } else if line.left > line.right {
                    Direction::Rtl
                } else {
                    Direction::Ltr
                },
                role: line.role,
                heading_level: line.heading_level,
                paragraph_break: line.paragraph_break,
                table_cell: line.table_cell,
            }
        })
        .collect()
}

/// `withRunningTitle`: lifts a separated first line aligned with a tagged header into the title.
fn with_running_title(lines: Vec<LineOf>) -> Vec<LineOf> {
    let Some(header) = lines
        .iter()
        .position(|line| line.role == Some(Role::Header))
    else {
        return lines;
    };
    let h = lines[header].clone();
    let parts: Vec<usize> = (0..lines.len())
        .filter(|&index| {
            let line = &lines[index];
            if (line.baseline - h.baseline).abs() > line.size.min(h.size) / 2.0 {
                return false;
            }
            if line.role == Some(Role::Header) {
                return true;
            }
            let next = lines.get(index + 1);
            line.role == Some(Role::Body)
                && index.checked_sub(1).map(|p| lines[p].block) != Some(line.block)
                && next.is_some_and(|next| {
                    next.block == line.block && line.baseline - next.baseline >= 2.0 * next.size
                })
        })
        .collect();
    if parts.len() < 2 {
        return lines;
    }
    let joined: Vec<&str> = parts.iter().map(|&i| lines[i].text.as_str()).collect();
    let rtl = strong_direction(&joined.join(" ")) == Some(Direction::Rtl);
    let mut sorted = parts.clone();
    sorted.sort_by(|&a, &b| {
        let (a, b) = (lines[a].low, lines[b].low);
        if rtl {
            b.total_cmp(&a)
        } else {
            a.total_cmp(&b)
        }
    });
    let title = LineOf {
        direction: if rtl { Direction::Rtl } else { Direction::Ltr },
        text: sorted
            .iter()
            .map(|&i| lines[i].text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        words: sorted
            .iter()
            .flat_map(|&i| lines[i].words.iter().copied())
            .collect(),
        low: parts
            .iter()
            .map(|&i| lines[i].low)
            .fold(f64::INFINITY, f64::min),
        high: parts
            .iter()
            .map(|&i| lines[i].high)
            .fold(f64::NEG_INFINITY, f64::max),
        ..h
    };
    lines
        .into_iter()
        .enumerate()
        .filter_map(|(index, line)| {
            if index == header {
                Some(title.clone())
            } else if parts.contains(&index) {
                None
            } else {
                Some(line)
            }
        })
        .collect()
}

fn blocks_of(lines: &[Line]) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    for line in with_running_title(lines_of(lines)) {
        match blocks.last_mut() {
            Some(last) if last.lines[0].block == line.block => {
                last.low = last.low.min(line.low);
                last.high = last.high.max(line.high);
                last.top = last.top.max(line.baseline);
                last.bottom = last.bottom.min(line.baseline);
                last.lines.push(line);
            }
            _ => blocks.push(Block {
                low: line.low,
                high: line.high,
                top: line.baseline,
                bottom: line.baseline,
                role: line.role,
                heading_level: line.heading_level,
                table_cell: line.table_cell,
                lines: vec![line],
            }),
        }
    }
    blocks
}

fn letter_count(block: &Block) -> usize {
    block.lines.iter().map(|line| letters(&line.text)).sum()
}

/// How most of the blocks' letters read.
fn direction_of<'a>(blocks: impl IntoIterator<Item = &'a Block>) -> Direction {
    let balance: i64 = blocks
        .into_iter()
        .flat_map(|block| &block.lines)
        .map(|line| {
            let sign = if line.direction == Direction::Rtl {
                1
            } else {
                -1
            };
            sign * letters(&line.text) as i64
        })
        .sum();
    if balance > 0 {
        Direction::Rtl
    } else {
        Direction::Ltr
    }
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[sorted.len() / 2]
}

fn block_median_size(block: &Block) -> f64 {
    median(&block.lines.iter().map(|line| line.size).collect::<Vec<_>>())
}

fn is_body(block: &Block) -> bool {
    matches!(block.role, None | Some(Role::Body))
}

fn estimate_body_size(blocks: &[Block]) -> Option<f64> {
    let candidates: Vec<&Block> = blocks
        .iter()
        .filter(|b| is_body(b) && b.lines.len() >= 2)
        .collect();
    let pool: Vec<f64> = if candidates.is_empty() {
        blocks
            .iter()
            .filter(|b| is_body(b))
            .flat_map(|b| b.lines.iter().map(|l| l.size))
            .collect()
    } else {
        candidates
            .iter()
            .flat_map(|b| b.lines.iter().map(|l| l.size))
            .collect()
    };
    let positive: Vec<f64> = pool.into_iter().filter(|size| *size > 0.0).collect();
    (!positive.is_empty()).then(|| median(&positive))
}

fn infer_heading_level(block: &Block, body: Option<f64>) -> u8 {
    if let Some(level) = block.heading_level {
        return level;
    }
    if let Some(body) = body.filter(|body| *body > 0.0) {
        let ratio = block_median_size(block) / body;
        if ratio >= HEADING_LEVEL1_SIZE_RATIO {
            return 1;
        }
    }
    2
}

fn looks_like_untagged_heading(block: &Block, body: Option<f64>) -> bool {
    let Some(body) = body.filter(|body| *body > 0.0) else {
        return false;
    };
    if block.role.is_some() || block.lines.is_empty() || block.lines.len() > HEADING_MAX_LINES {
        return false;
    }
    if block_median_size(block) < body * HEADING_MIN_SIZE_RATIO {
        return false;
    }
    let text = block
        .lines
        .iter()
        .map(|line| line.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if letters(&text) < 2 {
        return false;
    }
    // `/[,;-]\s*$/u`
    !matches!(text.trim_end().chars().last(), Some(',' | ';' | '-'))
}

/// Appends `line_text` and its stored-word indices to an existing paragraph. When `join`
/// merges or keeps a line-end hyphen tight across two lines, the combined word becomes a single
/// unmappable (`None`) token so later words keep their exact stored indices while edits to the
/// combined word are refused.
fn append_line_to_paragraph(
    text: &mut String,
    words: &mut Vec<Option<usize>>,
    line_text: &str,
    line_words: &[Option<usize>],
    join: crate::selection::hyphen::LineJoin,
) {
    use crate::selection::hyphen::LineJoin;
    match join {
        LineJoin::Join => {
            text.pop();
            text.push_str(line_text);
            if let Some(last) = words.last_mut() {
                *last = None;
            }
            words.extend(line_words.iter().skip(1).copied());
        }
        LineJoin::KeepHyphen => {
            text.push_str(line_text);
            if let Some(last) = words.last_mut() {
                *last = None;
            }
            words.extend(line_words.iter().skip(1).copied());
        }
        LineJoin::Space => {
            text.push(' ');
            text.push_str(line_text);
            words.extend_from_slice(line_words);
        }
    }
}

/// `paragraphsOf`: a column's paragraphs, joining lines, hyphenated words and continued sentences.
fn paragraphs_of<'a>(
    blocks: impl IntoIterator<Item = &'a Block>,
    direction: Direction,
    evidence: &[&str],
) -> (Vec<String>, WordMap) {
    let lines: Vec<(&LineOf, bool)> = blocks
        .into_iter()
        .flat_map(|block| {
            block
                .lines
                .iter()
                .enumerate()
                .map(|(i, line)| (line, i == 0))
        })
        .filter(|(line, _)| !line.text.trim().is_empty())
        .collect();
    let start = |line: &LineOf| {
        if direction == Direction::Rtl {
            -line.high
        } else {
            line.low
        }
    };
    let end = |line: &LineOf| {
        if direction == Direction::Rtl {
            -line.low
        } else {
            line.high
        }
    };
    let near = |index: usize, edge: &dyn Fn(&LineOf) -> f64| {
        let from = index.saturating_sub(NEIGHBOURHOOD);
        let to = (index + NEIGHBOURHOOD + 1).min(lines.len());
        median(
            &lines[from..to]
                .iter()
                .map(|(line, _)| edge(line))
                .collect::<Vec<_>>(),
        )
    };
    let mut paragraphs: Vec<String> = Vec::new();
    let mut word_map: WordMap = Vec::new();
    for (index, (line, starts_block)) in lines.iter().enumerate() {
        let text = line.text.trim();
        let indented = start(line) > near(index, &start) + INDENT_SHARE * line.size
            && (index == 0 || start(line) > start(lines[index - 1].0) + INDENT_SHARE * line.size);
        let after_short = index > 0
            && end(lines[index - 1].0) < near(index - 1, &end) - SHORT_LINE_SHARE * line.size;
        let hyphenated = paragraphs
            .last()
            .is_some_and(|previous| crate::selection::hyphen::ends_line_hyphen(previous));
        let lower = starts_lowercase(text);
        let starts_new_paragraph = line.paragraph_break == Some(true)
            || indented
            || after_short
            || (*starts_block && !hyphenated && !lower);
        match paragraphs.last_mut().zip(word_map.last_mut()) {
            None => {
                paragraphs.push(text.to_owned());
                word_map.push(line.words.clone());
            }
            Some(_) if starts_new_paragraph => {
                paragraphs.push(text.to_owned());
                word_map.push(line.words.clone());
            }
            Some((previous, previous_words)) => {
                let join = if hyphenated {
                    crate::selection::hyphen::decide_pair(previous, text, evidence)
                } else {
                    crate::selection::hyphen::LineJoin::Space
                };
                append_line_to_paragraph(previous, previous_words, text, &line.words, join);
            }
        }
    }
    (paragraphs, word_map)
}

/// A region of columns given left to right, listed in the order the region reads them.
fn region_of(
    columns: Vec<Vec<&Block>>,
    kind: Option<Kind>,
    evidence: &[&str],
) -> (Region, WordMap) {
    let direction = direction_of(columns.iter().flatten().copied());
    let mut ordered = columns;
    if direction == Direction::Rtl {
        ordered.reverse();
    }
    let mut column_paragraphs = Vec::with_capacity(ordered.len());
    let mut word_map = Vec::new();
    for blocks in &ordered {
        let (paragraphs, words) = paragraphs_of(
            blocks.iter().copied(),
            direction_of(blocks.iter().copied()),
            evidence,
        );
        column_paragraphs.push(paragraphs);
        word_map.extend(words);
    }
    (
        Region {
            columns: column_paragraphs,
            direction,
            kind,
            heading_level: None,
            table: None,
        },
        word_map,
    )
}

fn heading_region_of(block: &Block, body: Option<f64>, evidence: &[&str]) -> (Region, WordMap) {
    let mut joined = String::new();
    let mut words = Vec::new();
    for line in &block.lines {
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        if joined.is_empty() {
            joined = text.to_owned();
            words = line.words.clone();
        } else {
            let join = if crate::selection::hyphen::ends_line_hyphen(&joined) {
                crate::selection::hyphen::decide_pair(&joined, text, evidence)
            } else {
                crate::selection::hyphen::LineJoin::Space
            };
            append_line_to_paragraph(&mut joined, &mut words, text, &line.words, join);
        }
    }
    let (columns, word_map) = if joined.is_empty() {
        (vec![vec![]], vec![])
    } else {
        (vec![vec![joined]], vec![words])
    };
    (
        Region {
            columns,
            direction: direction_of([block]),
            kind: Some(Kind::Heading),
            heading_level: Some(infer_heading_level(block, body)),
            table: None,
        },
        word_map,
    )
}

fn table_region_of(blocks: &[&Block], evidence: &[&str]) -> (Region, WordMap) {
    let direction = direction_of(blocks.iter().copied());
    let (mut rows, mut cols) = (0, 0);
    let mut grouped: Vec<(TableCell, Vec<&Block>)> = Vec::new();
    for block in blocks {
        let Some(cell) = block.table_cell else {
            continue;
        };
        rows = rows.max(cell.row + cell.row_span.unwrap_or(1));
        cols = cols.max(cell.col + cell.col_span.unwrap_or(1));
        match grouped
            .iter_mut()
            .find(|(c, _)| c.row == cell.row && c.col == cell.col)
        {
            Some((_, members)) => members.push(block),
            None => grouped.push((cell, vec![block])),
        }
    }
    if rows == 0 || cols == 0 || rows > MAX_TABLE_ROWS || cols > MAX_TABLE_COLS {
        return region_of(vec![blocks.to_vec()], None, evidence);
    }
    // Stable, as `Array.prototype.sort`: equal keys keep their first-seen order.
    grouped.sort_by_key(|(cell, _)| (cell.row, cell.col));
    let mut cells = Vec::new();
    let mut word_map = Vec::new();
    let mut fallback: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for (cell, members) in &grouped {
        let cell_direction = direction_of(members.iter().copied());
        let (paragraphs, cell_words) =
            paragraphs_of(members.iter().copied(), cell_direction, evidence);
        let summary = paragraphs.join(" ").trim().to_owned();
        if !summary.is_empty() {
            fallback.entry(cell.row).or_default().push(summary);
        }
        word_map.extend(cell_words);
        cells.push(Cell {
            row: cell.row,
            col: cell.col,
            row_span: cell.row_span,
            col_span: cell.col_span,
            paragraphs,
            direction: Some(cell_direction),
        });
    }
    let lines: Vec<String> = fallback.into_values().map(|row| row.join("\t")).collect();
    (
        Region {
            columns: vec![if lines.is_empty() {
                vec![String::new()]
            } else {
                lines
            }],
            direction,
            kind: Some(Kind::Table),
            heading_level: None,
            table: Some(Table { rows, cols, cells }),
        },
        word_map,
    )
}

fn is_plain_prose(region: &Region) -> bool {
    matches!(region.kind, None | Some(Kind::Prose))
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
}

/// `readOcrLayerLayout`.
#[cfg(test)]
pub fn read(lines: &[Line]) -> Layout {
    read_mapped(lines).0
}

/// `readOcrLayerLayout`, carrying each layout paragraph's original stored word ordinals.
#[cfg(test)]
pub fn read_mapped(lines: &[Line]) -> (Layout, WordMap) {
    read_mapped_with_evidence(lines, &[])
}

/// `readOcrLayerLayout`, using `extra_evidence` (already extracted from sibling pages)
/// alongside the page's own lines for the line-end hyphen rule.
pub(crate) fn read_mapped_with_evidence(
    lines: &[Line],
    extra_evidence: &[&str],
) -> (Layout, WordMap) {
    let blocks = blocks_of(lines);
    if blocks.is_empty() {
        return (Layout::default(), Vec::new());
    }
    let mut evidence: Vec<&str> = Vec::with_capacity(lines.len() + extra_evidence.len());
    for line in lines {
        if !line.text.is_empty() {
            evidence.push(line.text.as_str());
        }
    }
    evidence.extend_from_slice(extra_evidence);
    let body = estimate_body_size(&blocks);
    let page_low = blocks.iter().map(|b| b.low).fold(f64::INFINITY, f64::min);
    let page_high = blocks
        .iter()
        .map(|b| b.high)
        .fold(f64::NEG_INFINITY, f64::max);
    let page_width = page_high - page_low;
    let narrow = |b: &Block| b.high - b.low < ASIDE_MAX_WIDTH_SHARE * page_width;
    let wide: Vec<&Block> = blocks.iter().filter(|b| !narrow(b)).collect();
    let band_low = if wide.is_empty() {
        f64::NEG_INFINITY
    } else {
        wide.iter().map(|b| b.low).fold(f64::INFINITY, f64::min)
    };
    let band_high = if wide.is_empty() {
        f64::INFINITY
    } else {
        wide.iter()
            .map(|b| b.high)
            .fold(f64::NEG_INFINITY, f64::max)
    };
    let implicit_aside =
        |b: &Block| b.role.is_none() && narrow(b) && (b.low < band_low || b.high > band_high);
    let flow: Vec<&Block> = blocks.iter().filter(|b| !implicit_aside(b)).collect();
    let mut asides: Vec<&Block> = blocks.iter().filter(|b| implicit_aside(b)).collect();
    let mut regions: Vec<(Region, WordMap)> = Vec::new();

    if !flow.is_empty() {
        let prose: Vec<&Block> = flow.iter().copied().filter(|b| is_body(b)).collect();
        let columns: Vec<&Block> = prose
            .iter()
            .copied()
            .filter(|b| b.lines.len() >= EXTENT_MIN_LINES)
            .collect();
        let extent = if !columns.is_empty() {
            columns
        } else if !prose.is_empty() {
            prose
        } else {
            flow.clone()
        };
        let left = extent.iter().map(|b| b.low).fold(f64::INFINITY, f64::min);
        let right = extent
            .iter()
            .map(|b| b.high)
            .fold(f64::NEG_INFINITY, f64::max);
        let gutter = (left + right) / 2.0;
        let slack = GUTTER_SLACK_SHARE * (right - left);
        let side_of = |b: &Block| {
            if b.high <= gutter + slack {
                Some(Side::Left)
            } else if b.low >= gutter - slack {
                Some(Side::Right)
            } else {
                None
            }
        };
        let two_columns = flow.iter().any(|b| side_of(b) == Some(Side::Left))
            && flow.iter().any(|b| side_of(b) == Some(Side::Right));
        let mut open: Option<Vec<(Side, Vec<&Block>)>> = None;
        let close = |open: &mut Option<Vec<(Side, Vec<&Block>)>>,
                     regions: &mut Vec<(Region, WordMap)>| {
            let Some(current) = open.take() else {
                return;
            };
            let sides: Vec<Vec<&Block>> = [Side::Left, Side::Right]
                .iter()
                .filter_map(|side| {
                    current
                        .iter()
                        .find(|(s, _)| s == side)
                        .map(|(_, b)| b.clone())
                })
                .collect();
            let overlap = sides.len() == 2 && {
                let tops = sides
                    .iter()
                    .map(|s| s.iter().map(|b| b.top).fold(f64::NEG_INFINITY, f64::max));
                let bottoms = sides
                    .iter()
                    .map(|s| s.iter().map(|b| b.bottom).fold(f64::INFINITY, f64::min));
                tops.fold(f64::INFINITY, f64::min) > bottoms.fold(f64::NEG_INFINITY, f64::max)
            };
            regions.push(if overlap {
                region_of(sides, None, &evidence)
            } else {
                let mut all: Vec<&Block> = sides.into_iter().flatten().collect();
                all.sort_by(|a, b| b.top.total_cmp(&a.top));
                region_of(vec![all], None, &evidence)
            });
        };
        let mut index = 0;
        while index < flow.len() {
            let block = flow[index];
            if block.role == Some(Role::Table)
                && let Some(cell) = block.table_cell
            {
                close(&mut open, &mut regions);
                let mut table = vec![block];
                while index + 1 < flow.len()
                    && flow[index + 1].role == Some(Role::Table)
                    && flow[index + 1].table_cell.map(|c| c.table_id) == Some(cell.table_id)
                {
                    index += 1;
                    table.push(flow[index]);
                }
                regions.push(table_region_of(&table, &evidence));
                index += 1;
                continue;
            }
            if block.role == Some(Role::Heading) {
                close(&mut open, &mut regions);
                regions.push(heading_region_of(block, body, &evidence));
                index += 1;
                continue;
            }
            let kind = match block.role {
                Some(Role::Note) => Some(Kind::Note),
                Some(Role::Caption) => Some(Kind::Caption),
                Some(Role::Header) => Some(Kind::Header),
                Some(Role::Footer) => Some(Kind::Footer),
                Some(Role::Aside) => Some(Kind::Aside),
                _ => None,
            };
            if kind.is_some() {
                close(&mut open, &mut regions);
                regions.push(region_of(vec![vec![block]], kind, &evidence));
                index += 1;
                continue;
            }
            let side = side_of(block);
            if side.is_none() && block.role.is_none() && looks_like_untagged_heading(block, body) {
                close(&mut open, &mut regions);
                regions.push(heading_region_of(block, body, &evidence));
                index += 1;
                continue;
            }
            if two_columns
                && open.is_some()
                && side.is_none()
                && block.role.is_none()
                && letter_count(block) < FULL_WIDTH_MIN_LETTERS
            {
                asides.push(block);
                index += 1;
                continue;
            }
            let Some(side) = side else {
                close(&mut open, &mut regions);
                regions.push(region_of(vec![vec![block]], None, &evidence));
                index += 1;
                continue;
            };
            let current = open.get_or_insert_with(Vec::new);
            match current.iter_mut().find(|(s, _)| *s == side) {
                Some((_, members)) => members.push(block),
                None => current.push((side, vec![block])),
            }
            index += 1;
        }
        close(&mut open, &mut regions);
    }
    if !asides.is_empty() {
        regions.push(region_of(vec![asides], None, &evidence));
    }
    let mut merged: Vec<(Region, WordMap)> = Vec::new();
    for (region, words) in regions
        .into_iter()
        .filter(|(r, _)| r.kind == Some(Kind::Table) || r.columns.iter().any(|c| !c.is_empty()))
    {
        let mergeable = |previous: &Region| {
            previous.columns.len() == 1
                && region.columns.len() == 1
                && previous.direction == region.direction
                && ((is_plain_prose(previous) && is_plain_prose(&region))
                    || (previous.kind == Some(Kind::Note) && region.kind == Some(Kind::Note)))
        };
        match merged.last_mut() {
            Some((previous, previous_words)) if mergeable(previous) => {
                let more = region.columns.into_iter().next().unwrap_or_default();
                previous.columns[0].extend(more);
                previous.direction = region.direction;
                previous_words.extend(words);
            }
            _ => merged.push((region, words)),
        }
    }
    let (regions, word_maps): (Vec<_>, Vec<_>) = merged.into_iter().unzip();
    (
        Layout { regions },
        word_maps.into_iter().flatten().collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// Every case `desktop/scripts/export-ocr-layout.mjs` recorded from the TypeScript function.
    #[test]
    fn reproduces_read_ocr_layer_layout() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../tests/fixtures/ocr-layout.json")).unwrap();
        assert!(cases.len() >= 10);
        for case in cases {
            let lines: Vec<Line> = serde_json::from_value(case["lines"].clone()).unwrap();
            let expected: Layout = serde_json::from_value(case["layout"].clone()).unwrap();
            assert_eq!(read(&lines), expected, "{}", case["name"]);
        }
    }

    #[test]
    fn strong_direction_reads_the_first_directional_letter() {
        assert_eq!(strong_direction("123 שלום abc"), Some(Direction::Rtl));
        assert_eq!(strong_direction("12 ქართ"), Some(Direction::Ltr));
        assert_eq!(strong_direction("12 —"), None);
        assert!(ends_hyphenated("exam-") && !ends_hyphenated("12-"));
        assert!(starts_lowercase("élan") && !starts_lowercase("Élan"));
    }

    #[test]
    fn t476_p1_layout_paragraph_break_evidence_digits_and_names() {
        let line = |text: &str, baseline: f64, paragraph_break: Option<bool>| Line {
            text: text.into(),
            block: 0,
            left: 100.0,
            right: 500.0,
            baseline,
            size: 12.0,
            role: None,
            heading_level: None,
            table_cell: None,
            paragraph_break,
        };
        // Explicit paragraph break checked BEFORE hyphen join.
        let layout = read(&[
            line("first-", 100.0, None),
            line("second", 116.0, Some(true)),
        ]);
        assert_eq!(layout.regions[0].columns[0], vec!["first-", "second"]);

        // Document evidence, digits, and compound name.
        let layout = read(&[
            line("A well-", 100.0, None),
            line("known fact is well-known.", 116.0, None),
            line("Years 1914-", 132.0, None),
            line("1918 and Rimsky-", 148.0, None),
            line("Korsakov.", 164.0, None),
        ]);
        assert_eq!(
            layout.regions[0].columns[0],
            vec!["A well-known fact is well-known. Years 1914-1918 and Rimsky-Korsakov."]
        );
    }
}
