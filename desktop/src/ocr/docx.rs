//! DOCX of the document's text (A05, section 11.1 item 6), ported from `app/utils/docxStreaming.ts`:
//! plain pages stay apart with page breaks; OCR-layout pages style headings, notes and captions, set
//! structured tables as `<w:tbl>`, drop repeated running headers and folios, set columns side by side and
//! join paragraphs a page turn broke mid-sentence. Runs split where the text changes strong direction,
//! so a Latin code in a right-to-left paragraph is not marked right to left.
//!
//! `word/document.xml` streams through DEFLATE with a data descriptor, so a book is never held whole.
//! `desktop/tests/fixtures/docx-document.json` holds the TypeScript writer's `document.xml` for each
//! case; this port writes the same bytes.
use super::{
    layout::{self, Direction, Kind, Layout, Region, Table},
    review,
};
use flate2::{Compression, Crc, write::DeflateEncoder};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
};
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

/// `DOCX_MAX_TEXT_RUN_CHARACTERS`. D28: counted in characters, not UTF-16 units.
const MAX_RUN: usize = 64 * 1024;
const COLUMN_GUTTER_TWIPS: u32 = 360;
const TEXT_WIDTH_TWIPS: u32 = 9360;
const FULL_WIDTH: u32 = 5000;
const MAX_RUNNING_HEADER_MEMORY: usize = 64;
const RUNNING_HEADER_LOOKBACK: u32 = 4;

/// Which paragraphs of a page's column or cell the reader set a direction for: by region (before
/// running headers are dropped) and column or cell, then paragraph.
pub type Directions = HashMap<(usize, usize), HashMap<usize, bool>>;

/// A page of text: its lines, or how its layout sets them.
#[derive(Clone, Debug, Default)]
pub struct DocxPage {
    pub text: String,
    pub layout: Option<Layout>,
    pub number: Option<u32>,
    pub directions: Directions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Heading1,
    Heading2,
    Heading3,
    NoteText,
    Caption,
    AsideText,
}

impl Style {
    fn id(self) -> &'static str {
        match self {
            Self::Heading1 => "Heading1",
            Self::Heading2 => "Heading2",
            Self::Heading3 => "Heading3",
            Self::NoteText => "NoteText",
            Self::Caption => "Caption",
            Self::AsideText => "AsideText",
        }
    }
}

enum Part {
    Markup(String),
    Paragraph {
        text: String,
        rtl: bool,
        style: Option<Style>,
    },
}

fn is_mark(c: char) -> bool {
    c.general_category_group() == GeneralCategoryGroup::Mark
}

fn is_digit(c: char) -> bool {
    c.general_category() == GeneralCategory::DecimalNumber
}

/// `escapeXml`, dropping what XML 1.0 cannot carry.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t'
            | '\n'
            | '\r'
            | '\u{20}'..='\u{D7FF}'
            | '\u{E000}'..='\u{FFFD}'
            | '\u{10000}'.. => out.push(c),
            _ => {}
        }
    }
    out
}

/// `closeOpenedBrackets`: a bracket pair takes the direction of the span inside it (bidi rule N0).
fn close_opened_brackets(text: &[char], length: usize, limit: usize) -> usize {
    let mut expected: Vec<char> = Vec::new();
    let mut open = 0;
    let mut end = length;
    for (index, &c) in text.iter().enumerate().take(limit) {
        if index == length {
            open = expected.len();
        }
        if index >= length && open == 0 {
            break;
        }
        if let Some(at) = "([{".find(c) {
            expected.push(")]}".as_bytes()[at] as char);
        } else if Some(&c) == expected.last() {
            expected.pop();
            if expected.len() < open {
                open = expected.len();
                end = index + 1;
            }
        }
    }
    end
}

/// `takeTextRun`: where the run from `start` ends, and whether it reads right to left.
fn take_run(text: &[char], start: usize, paragraph_rtl: bool) -> (usize, bool) {
    let window = &text[start..(start + MAX_RUN).min(text.len())];
    let opposite = |c: char| {
        if paragraph_rtl {
            layout::is_ltr_strong(c)
        } else {
            layout::is_rtl_strong(c)
        }
    };
    let own = |c: char| {
        if paragraph_rtl {
            layout::is_rtl_strong(c)
        } else {
            layout::is_ltr_strong(c)
        }
    };
    let mut length = window
        .iter()
        .position(|c| opposite(*c))
        .unwrap_or(window.len());
    let opposed = length == 0 && !window.is_empty();
    if opposed {
        // The span ends with its last letter or digit, and their marks, before the paragraph's own direction resumes.
        let resumes = window.iter().position(|c| own(*c)).unwrap_or(window.len());
        let mut index = 0;
        while index < window.len() && index < resumes {
            if opposite(window[index]) || is_digit(window[index]) {
                let mut after = index + 1;
                while after < window.len() && is_mark(window[after]) {
                    after += 1;
                }
                length = after;
                index = after;
            } else {
                index += 1;
            }
        }
        length = close_opened_brackets(window, length, resumes);
    }
    let mut end = start + length;
    if end < text.len() && length == window.len() {
        // Never part a letter from its combining marks.
        let mut boundary = end;
        while boundary > start && is_mark(text[boundary]) {
            boundary -= 1;
        }
        if boundary > start {
            end = boundary;
        }
    }
    let end = if end > start {
        end
    } else {
        (start + 1).min(text.len())
    };
    (end, opposed != paragraph_rtl)
}

fn paragraph_prefix(rtl: bool, style: Option<Style>) -> String {
    if style.is_none() && !rtl {
        return "<w:p>".into();
    }
    let style = style.map_or_else(String::new, |s| format!("<w:pStyle w:val=\"{}\"/>", s.id()));
    let bidi = if rtl { "<w:bidi/>" } else { "" };
    format!("<w:p><w:pPr>{style}{bidi}</w:pPr>")
}

fn run_prefix(rtl: bool) -> &'static str {
    if rtl {
        "<w:r><w:rPr><w:rtl/></w:rPr><w:t xml:space=\"preserve\">"
    } else {
        "<w:r><w:t xml:space=\"preserve\">"
    }
}

const DOCUMENT_XML_PREFIX: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>";
const PAGE_BREAK: &str = "<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>";
const SECTION: &str = "<w:sectPr><w:pgSz w:w=\"12240\" w:h=\"15840\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\" w:header=\"720\" w:footer=\"720\" w:gutter=\"0\"/></w:sectPr>";

fn columns_table_start(columns: usize, rtl: bool) -> String {
    let borders: String = ["top", "left", "bottom", "right", "insideH", "insideV"]
        .iter()
        .map(|edge| format!("<w:{edge} w:val=\"nil\"/>"))
        .collect();
    format!(
        "<w:tbl><w:tblPr>{}<w:tblW w:w=\"{FULL_WIDTH}\" w:type=\"pct\"/><w:tblLayout w:type=\"fixed\"/><w:tblBorders>{borders}</w:tblBorders><w:tblCellMar><w:left w:w=\"0\" w:type=\"dxa\"/><w:right w:w=\"{COLUMN_GUTTER_TWIPS}\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr><w:tblGrid>{}</w:tblGrid><w:tr>",
        if rtl { "<w:bidiVisual/>" } else { "" },
        format!("<w:gridCol w:w=\"{}\"/>", TEXT_WIDTH_TWIPS / columns as u32).repeat(columns),
    )
}

fn structured_table_start(columns: u32) -> String {
    let borders: String = ["top", "left", "bottom", "right", "insideH", "insideV"]
        .iter()
        .map(|edge| {
            format!("<w:{edge} w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"BFBFBF\"/>")
        })
        .collect();
    format!(
        "<w:tbl><w:tblPr><w:tblW w:w=\"{FULL_WIDTH}\" w:type=\"pct\"/><w:tblLayout w:type=\"fixed\"/><w:tblBorders>{borders}</w:tblBorders><w:tblCellMar><w:top w:w=\"60\" w:type=\"dxa\"/><w:bottom w:w=\"60\" w:type=\"dxa\"/><w:left w:w=\"100\" w:type=\"dxa\"/><w:right w:w=\"100\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr><w:tblGrid>{}</w:tblGrid>",
        format!("<w:gridCol w:w=\"{}\"/>", TEXT_WIDTH_TWIPS / columns).repeat(columns as usize),
    )
}

fn style_for(region: &Region) -> Option<Style> {
    match region.kind {
        Some(Kind::Heading) => Some(match region.heading_level {
            Some(1) => Style::Heading1,
            Some(3) => Style::Heading3,
            _ => Style::Heading2,
        }),
        Some(Kind::Note) => Some(Style::NoteText),
        Some(Kind::Caption) => Some(Style::Caption),
        Some(Kind::Aside | Kind::Header | Kind::Footer) => Some(Style::AsideText),
        _ => None,
    }
}

/// What stands at each place of a table's grid.
#[derive(Clone)]
enum Slot {
    Start {
        cell: usize,
        col_span: u32,
        row_span: u32,
    },
    Continued {
        col_span: u32,
    },
    Covered,
}

/// The cells of a table by row and column, a place without a cell left empty.
fn table_grid(table: &Table) -> Vec<Vec<Option<Slot>>> {
    let (rows, cols) = (table.rows as usize, table.cols as usize);
    let mut grid: Vec<Vec<Option<Slot>>> = vec![vec![None; cols]; rows];
    let mut order: Vec<usize> = (0..table.cells.len()).collect();
    order.sort_by_key(|&i| (table.cells[i].row, table.cells[i].col));
    for i in order {
        let cell = &table.cells[i];
        let (r, c) = (cell.row as usize, cell.col as usize);
        if r >= rows || c >= cols || grid[r][c].is_some() {
            continue;
        }
        let max_col = cell.col_span.unwrap_or(1).min((cols - c) as u32);
        let max_row = cell.row_span.unwrap_or(1).min((rows - r) as u32);
        let mut col_span = 1;
        while col_span < max_col && grid[r][c + col_span as usize].is_none() {
            col_span += 1;
        }
        let mut row_span = 1;
        while row_span < max_row
            && (0..col_span as usize).all(|dc| grid[r + row_span as usize][c + dc].is_none())
        {
            row_span += 1;
        }
        grid[r][c] = Some(Slot::Start {
            cell: i,
            col_span,
            row_span,
        });
        for dc in 1..col_span as usize {
            grid[r][c + dc] = Some(Slot::Covered);
        }
        for dr in 1..row_span as usize {
            grid[r + dr][c] = Some(Slot::Continued { col_span });
            for dc in 1..col_span as usize {
                grid[r + dr][c + dc] = Some(Slot::Covered);
            }
        }
    }
    grid
}

/// A page as HTML for the clipboard: headings with their level, tables with their cells, and each
/// paragraph's direction. Only the page's text goes in, escaped.
pub fn html(page: &DocxPage) -> String {
    let paragraphs = |out: &mut String, tag: &str, texts: &[String], key: (usize, usize)| {
        for (index, text) in texts.iter().enumerate() {
            let set = page.directions.get(&key).and_then(|set| set.get(&index));
            let rtl = set.map_or_else(|| review::paragraph_rtl(text, false), |rtl| *rtl);
            let dir = if rtl { "rtl" } else { "ltr" };
            // `&apos;` is XML; not every HTML reader knows it.
            let text = escape(text).replace("&apos;", "'");
            out.push_str(&format!("<{tag} dir=\"{dir}\">{text}</{tag}>"));
        }
    };
    let mut out =
        String::from("<meta http-equiv=\"content-type\" content=\"text/html; charset=utf-8\">");
    let regions = page.layout.iter().flat_map(|layout| &layout.regions);
    for (r, region) in regions.enumerate() {
        let Some(table) = &region.table else {
            let tag = match style_for(region) {
                Some(Style::Heading1) => "h1",
                Some(Style::Heading2) => "h2",
                Some(Style::Heading3) => "h3",
                _ => "p",
            };
            for (c, column) in region.columns.iter().enumerate() {
                paragraphs(&mut out, tag, column, (r, c));
            }
            continue;
        };
        out.push_str("<table border=\"1\" cellspacing=\"0\" dir=\"ltr\">");
        for row in table_grid(table) {
            out.push_str("<tr>");
            for slot in row {
                match slot {
                    Some(Slot::Start {
                        cell,
                        col_span,
                        row_span,
                    }) => {
                        out.push_str(&format!(
                            "<td colspan=\"{col_span}\" rowspan=\"{row_span}\">"
                        ));
                        paragraphs(&mut out, "p", &table.cells[cell].paragraphs, (r, cell));
                        out.push_str("</td>");
                    }
                    Some(Slot::Continued { .. } | Slot::Covered) => {}
                    None => out.push_str("<td></td>"),
                }
            }
            out.push_str("</tr>");
        }
        out.push_str("</table>");
    }
    out
}

fn plain_prose(region: &Region) -> bool {
    matches!(region.kind, None | Some(Kind::Prose)) && region.columns.len() == 1
}

/// `FOLIO_RE`: a page number, plain or roman, perhaps between dashes.
fn is_folio(text: &str) -> bool {
    let mut t = text.trim();
    for dash in ['-', '–', '—'] {
        if let Some(rest) = t.strip_prefix(dash) {
            t = rest.trim_start();
            break;
        }
    }
    for dash in ['-', '–', '—'] {
        if let Some(rest) = t.strip_suffix(dash) {
            t = rest.trim_end();
            break;
        }
    }
    let digits = !t.is_empty() && t.len() <= 5 && t.bytes().all(|b| b.is_ascii_digit());
    digits || (t.len() <= 8 && crate::page_labels::parse_roman(t).is_some())
}

/// `SENTENCE_END_RE`
fn ends_sentence(text: &str) -> bool {
    text.trim_end()
        .chars()
        .last()
        .is_some_and(|c| ".!?؟。:»”\"')]…".contains(c))
}

/// `looksOpenParagraph`: a paragraph that runs on past the page.
fn looks_open(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    layout::ends_hyphenated(trimmed)
        || (trimmed.encode_utf16().count() >= 20 && !ends_sentence(trimmed))
}

/// `joinCrossPageParagraphs`
fn join_across(previous: &str, next: &str) -> String {
    let left = previous.trim_end();
    let right = next.trim_start();
    if layout::ends_hyphenated(left) && layout::starts_lowercase(right) {
        let mut joined = left.to_owned();
        joined.pop();
        joined.push_str(right);
        joined
    } else {
        format!("{left} {right}")
    }
}

/// `normalizeRunningHeaderKey`
fn header_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// A printed decimal folio at either edge of a normalized header.
fn numbered_title(key: &str) -> Option<(&str, u32, bool)> {
    let number = |text: &str| {
        (!text.is_empty() && text.len() <= 5 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse::<u32>().ok())
            .flatten()
    };
    let leading = key
        .split_once(' ')
        .and_then(|(first, title)| number(first).map(|n| (title, n, true)));
    let trailing = key
        .rsplit_once(' ')
        .and_then(|(title, last)| number(last).map(|n| (title, n, false)));
    match (leading, trailing) {
        (Some(value), None) | (None, Some(value)) => Some(value),
        _ => None,
    }
}

struct NumberedHeader {
    page: u32,
    kind: Kind,
    title: String,
    offset: i64,
    leading: bool,
}

/// `DocxBodyWriter`: lays pages out as the document body.
struct Body {
    fallback_rtl: bool,
    has_content: bool,
    previous_page: Option<u32>,
    directions: Directions,
    ends_with_table: bool,
    pending: Option<(String, bool)>,
    seen_headers: HashSet<String>,
    numbered_headers: Vec<NumberedHeader>,
}

impl Body {
    fn rtl(&self, text: &str) -> bool {
        review::paragraph_rtl(text, self.fallback_rtl)
    }

    fn paragraphs(
        &mut self,
        out: &mut Vec<Part>,
        texts: &[String],
        style: Option<Style>,
        key: Option<(usize, usize)>,
    ) {
        for (index, text) in texts.iter().enumerate() {
            let rtl = key
                .and_then(|key| self.directions.get(&key)?.get(&index).copied())
                .unwrap_or_else(|| self.rtl(text));
            out.push(Part::Paragraph {
                text: text.clone(),
                rtl,
                style,
            });
            self.ends_with_table = false;
        }
    }

    fn suppress(&mut self, region: &Region, continued: bool) -> bool {
        if !matches!(region.kind, Some(Kind::Header | Kind::Footer)) {
            return false;
        }
        let texts: Vec<&str> = region
            .columns
            .iter()
            .flatten()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .collect();
        if texts.is_empty() || texts.iter().all(|t| is_folio(t)) {
            return true;
        }
        let key = header_key(&texts.join(" "));
        if key.is_empty() {
            return true;
        }
        // Printed page numbers often differ from PDF page numbers, and
        // verso and recto titles may alternate. Look for a matching signed
        // offset within the recent contiguous source pages.
        let mut follows_folio = false;
        if let (Some(page), Some(kind), Some((title, printed, leading))) =
            (self.previous_page, region.kind, numbered_title(&key))
            // A single-word title with a number can simply name a chapter or
            // section. Preserve it rather than infer a folio from arithmetic.
            && title.split_whitespace()
                .filter(|word| word.chars().any(layout::is_letter_char))
                .nth(1).is_some()
        {
            let offset = i64::from(printed) - i64::from(page);
            let mut matching = self.numbered_headers.iter().filter(|old| {
                old.page < page && old.kind == kind && old.title == title && old.offset == offset
            });
            if let Some(old) = matching.next() {
                // Two consecutive trailing numbers equal to their PDF page
                // numbers can be distinct headings with independent body text.
                // Keep the ambiguous second title until a repeated run emerges.
                follows_folio = offset != 0
                    || leading
                    || old.leading
                    || page - old.page > 1
                    || continued
                    || matching.any(|other| other.page != old.page);
            }
            if self.numbered_headers.len() < MAX_RUNNING_HEADER_MEMORY
                && !self.numbered_headers.iter().any(|old| {
                    old.page == page
                        && old.kind == kind
                        && old.title == title
                        && old.offset == offset
                })
            {
                self.numbered_headers.push(NumberedHeader {
                    page,
                    kind,
                    title: title.to_owned(),
                    offset,
                    leading,
                });
            }
        }
        if self.seen_headers.contains(&key) {
            return true;
        }
        if !follows_folio && self.seen_headers.len() < MAX_RUNNING_HEADER_MEMORY {
            self.seen_headers.insert(key);
        }
        follows_folio
    }

    fn table(&mut self, out: &mut Vec<Part>, table: &Table, region: usize) {
        let grid = table_grid(table);
        let unit = FULL_WIDTH / table.cols;
        out.push(Part::Markup(structured_table_start(table.cols)));
        for row in &grid {
            out.push(Part::Markup("<w:tr>".into()));
            for slot in row {
                match slot {
                    Some(Slot::Covered) => {}
                    Some(Slot::Start {
                        cell,
                        col_span,
                        row_span,
                    }) => {
                        let span = if *col_span > 1 {
                            format!("<w:gridSpan w:val=\"{col_span}\"/>")
                        } else {
                            String::new()
                        };
                        let merge = if *row_span > 1 {
                            "<w:vMerge w:val=\"restart\"/>"
                        } else {
                            ""
                        };
                        out.push(Part::Markup(format!(
                            "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"pct\"/>{span}{merge}</w:tcPr>",
                            unit * col_span
                        )));
                        let paragraphs = &table.cells[*cell].paragraphs;
                        let texts = if paragraphs.is_empty() {
                            vec![String::new()]
                        } else {
                            paragraphs.clone()
                        };
                        self.paragraphs(out, &texts, None, Some((region, *cell)));
                        out.push(Part::Markup("</w:tc>".into()));
                    }
                    Some(Slot::Continued { col_span }) => {
                        let span = if *col_span > 1 {
                            format!("<w:gridSpan w:val=\"{col_span}\"/>")
                        } else {
                            String::new()
                        };
                        out.push(Part::Markup(format!(
                            "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"pct\"/>{span}<w:vMerge/></w:tcPr><w:p/></w:tc>",
                            unit * col_span
                        )));
                    }
                    None => out.push(Part::Markup(format!(
                        "<w:tc><w:tcPr><w:tcW w:w=\"{unit}\" w:type=\"pct\"/></w:tcPr><w:p/></w:tc>"
                    ))),
                }
            }
            out.push(Part::Markup("</w:tr>".into()));
        }
        out.push(Part::Markup("</w:tbl>".into()));
        self.ends_with_table = true;
    }

    fn flush_pending(&mut self, out: &mut Vec<Part>) {
        if let Some((text, rtl)) = self.pending.take() {
            out.push(Part::Paragraph {
                text,
                rtl,
                style: None,
            });
            self.ends_with_table = false;
        }
    }

    fn page(&mut self, page: &DocxPage) -> Vec<Part> {
        let mut out = Vec::new();
        if let (Some(number), Some(previous)) = (page.number, self.previous_page)
            && number != previous + 1
        {
            self.flush_pending(&mut out);
        }
        if let (Some(number), Some(previous)) = (page.number, self.previous_page)
            && previous.checked_add(1) == Some(number)
        {
            self.numbered_headers
                .retain(|old| number - old.page <= RUNNING_HEADER_LOOKBACK);
        } else {
            self.numbered_headers.clear();
        }
        self.previous_page = page.number;
        self.directions = page.directions.clone();
        let raw = page
            .layout
            .as_ref()
            .filter(|layout| !layout.regions.is_empty());
        let Some(raw) = raw else {
            self.flush_pending(&mut out);
            if self.has_content {
                out.push(Part::Markup(PAGE_BREAK.into()));
            }
            self.has_content = true;
            let lines: Vec<String> = page
                .text
                .split('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
                .collect();
            self.paragraphs(&mut out, &lines, None, None);
            return out;
        };
        let continued = self.pending.as_ref().is_some_and(|(tail, _)| {
            raw.regions
                .iter()
                .find(|r| !matches!(r.kind, Some(Kind::Header | Kind::Footer)))
                .filter(|r| plain_prose(r))
                .and_then(|r| r.columns[0].first())
                .is_some_and(|lead| {
                    layout::ends_hyphenated(tail.trim_end())
                        || layout::starts_lowercase(lead.trim_start())
                })
        });
        let regions: Vec<(usize, &Region)> = raw
            .regions
            .iter()
            .enumerate()
            .filter(|(_, region)| !self.suppress(region, continued))
            .collect();
        let Some(&(first_index, first)) = regions.first() else {
            self.flush_pending(&mut out);
            return out;
        };
        let mut merged_lead = false;
        let lead = plain_prose(first)
            .then(|| first.columns[0].first())
            .flatten();
        let lead_overridden = self
            .directions
            .get(&(first_index, 0))
            .is_some_and(|overrides| overrides.contains_key(&0));
        match (&self.pending, lead) {
            (Some((tail, _)), Some(lead))
                if !lead_overridden
                    && (layout::ends_hyphenated(tail.trim_end())
                        || layout::starts_lowercase(lead.trim_start())) =>
            {
                let joined = join_across(tail, lead);
                self.pending = None;
                merged_lead = true;
                if regions.len() == 1 && first.columns[0].len() == 1 && looks_open(&joined) {
                    let rtl = self.rtl(&joined);
                    self.pending = Some((joined, rtl));
                    return out;
                }
                let rtl = self.rtl(&joined);
                out.push(Part::Paragraph {
                    text: joined,
                    rtl,
                    style: None,
                });
                self.ends_with_table = false;
            }
            _ => {
                self.flush_pending(&mut out);
                if self.has_content {
                    out.push(Part::Markup(PAGE_BREAK.into()));
                }
            }
        }
        self.has_content = true;
        let count = regions.len();
        for (position, (index, region)) in regions.into_iter().enumerate() {
            let last = position + 1 == count;
            if region.kind == Some(Kind::Table)
                && let Some(table) = &region.table
            {
                self.table(&mut out, table, index);
                continue;
            }
            if region.columns.len() == 1 {
                let style = style_for(region);
                let column = &region.columns[0];
                let from = usize::from(merged_lead && position == 0);
                let overrides = self
                    .directions
                    .get(&(index, 0))
                    .cloned()
                    .unwrap_or_default();
                let hold = !overrides.contains_key(&(column.len().wrapping_sub(1)))
                    && last
                    && plain_prose(region)
                    && column.len() > from
                    && looks_open(&column[column.len() - 1]);
                let to = if hold { column.len() - 1 } else { column.len() };
                for (i, text) in column.iter().enumerate().take(to).skip(from) {
                    let rtl = overrides.get(&i).copied().unwrap_or_else(|| self.rtl(text));
                    out.push(Part::Paragraph {
                        text: text.clone(),
                        rtl,
                        style,
                    });
                    self.ends_with_table = false;
                }
                if hold {
                    let tail = column[column.len() - 1].clone();
                    let rtl = self.rtl(&tail);
                    self.pending = Some((tail, rtl));
                }
                continue;
            }
            out.push(Part::Markup(columns_table_start(
                region.columns.len(),
                region.direction == Direction::Rtl,
            )));
            let width = FULL_WIDTH / region.columns.len() as u32;
            for (c, column) in region.columns.iter().enumerate() {
                out.push(Part::Markup(format!(
                    "<w:tc><w:tcPr><w:tcW w:w=\"{width}\" w:type=\"pct\"/></w:tcPr>"
                )));
                let texts = if column.is_empty() {
                    vec![String::new()]
                } else {
                    column.clone()
                };
                self.paragraphs(&mut out, &texts, None, Some((index, c)));
                out.push(Part::Markup("</w:tc>".into()));
            }
            out.push(Part::Markup("</w:tr></w:tbl>".into()));
            self.ends_with_table = true;
        }
        out
    }

    fn finish(&mut self) -> Vec<Part> {
        let mut out = Vec::new();
        self.flush_pending(&mut out);
        out
    }

    fn end(&mut self) -> String {
        let mut tail = String::new();
        if let Some((text, rtl)) = self.pending.take() {
            tail = format!(
                "{}{}{}</w:t></w:r></w:p>",
                paragraph_prefix(rtl, None),
                run_prefix(rtl),
                escape(&text)
            );
            self.ends_with_table = false;
        }
        format!(
            "{tail}{}{SECTION}</w:body></w:document>",
            if self.ends_with_table { "<w:p/>" } else { "" }
        )
    }
}

fn paragraph_xml(text: &str, rtl: bool, style: Option<Style>) -> String {
    let mut xml = paragraph_prefix(rtl, style);
    if text.is_empty() {
        xml.push_str(run_prefix(rtl));
        xml.push_str("</w:t></w:r></w:p>");
        return xml;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut start = 0;
    while start < chars.len() {
        let (end, run_rtl) = take_run(&chars, start, rtl);
        xml.push_str(run_prefix(run_rtl));
        xml.push_str(&escape(&chars[start..end].iter().collect::<String>()));
        xml.push_str("</w:t></w:r>");
        start = end;
    }
    xml.push_str("</w:p>");
    xml
}

fn part_xml(part: Part) -> String {
    match part {
        Part::Markup(xml) => xml,
        Part::Paragraph { text, rtl, style } => paragraph_xml(&text, rtl, style),
    }
}

/// `word/document.xml` for `pages`, a piece at a time.
pub struct DocumentXml {
    body: Body,
    started: bool,
}

impl DocumentXml {
    /// `fallback_rtl`: a paragraph with no strong letter reads right to left (a right-to-left OCR language).
    pub fn new(fallback_rtl: bool) -> Self {
        Self {
            body: Body {
                fallback_rtl,
                has_content: false,
                previous_page: None,
                directions: Directions::new(),
                ends_with_table: false,
                pending: None,
                seen_headers: HashSet::new(),
                numbered_headers: Vec::new(),
            },
            started: false,
        }
    }

    pub fn page(&mut self, page: &DocxPage) -> String {
        let mut xml = if std::mem::replace(&mut self.started, true) {
            String::new()
        } else {
            DOCUMENT_XML_PREFIX.to_owned()
        };
        for part in self.body.page(page) {
            xml.push_str(&part_xml(part));
        }
        xml
    }

    pub fn end(mut self) -> String {
        let mut xml = if self.started {
            String::new()
        } else {
            DOCUMENT_XML_PREFIX.to_owned()
        };
        for part in self.body.finish() {
            xml.push_str(&part_xml(part));
        }
        xml.push_str(&self.body.end());
        xml
    }
}

const CONTENT_TYPES_XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/><Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/></Types>";
const RELS_XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>";
const DOCUMENT_RELS_XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/></Relationships>";
const STYLES_XML: &str = include_str!("docx-styles.xml");

/// A ZIP writer that counts what it wrote.
struct Counting<W: Write> {
    inner: W,
    written: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct Entry {
    name: &'static str,
    crc: u32,
    size: u32,
    compressed: u32,
    offset: u32,
    deflated: bool,
}

fn zip32(value: u64, what: &str) -> io::Result<u32> {
    u32::try_from(value)
        .map_err(|_| io::Error::other(format!("DOCX ZIP {what} exceeds the ZIP32 limit")))
}

fn local_header(name: &str, crc: u32, compressed: u32, size: u32, deflated: bool) -> Vec<u8> {
    let mut h = Vec::with_capacity(30 + name.len());
    h.extend(0x0403_4b50u32.to_le_bytes());
    h.extend(20u16.to_le_bytes());
    h.extend((if deflated { 0x08u16 } else { 0 }).to_le_bytes());
    h.extend((if deflated { 8u16 } else { 0 }).to_le_bytes());
    h.extend([0u8; 4]);
    h.extend(crc.to_le_bytes());
    h.extend(compressed.to_le_bytes());
    h.extend(size.to_le_bytes());
    h.extend((name.len() as u16).to_le_bytes());
    h.extend(0u16.to_le_bytes());
    h.extend(name.as_bytes());
    h
}

/// Writes the DOCX of `pages` to `out`. `cancelled` is asked before each page; a stop leaves `out`
/// partial, so the caller writes to a private file and publishes it only on success.
pub fn write(
    out: impl Write,
    pages: impl IntoIterator<Item = io::Result<DocxPage>>,
    fallback_rtl: bool,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()> {
    let mut out = Counting {
        inner: out,
        written: 0,
    };
    let mut entries: Vec<Entry> = Vec::new();
    let stored = |out: &mut Counting<_>,
                  entries: &mut Vec<Entry>,
                  name: &'static str,
                  data: &str|
     -> io::Result<()> {
        let mut crc = Crc::new();
        crc.update(data.as_bytes());
        let size = zip32(data.len() as u64, "entry size")?;
        let offset = zip32(out.written, "offset")?;
        out.write_all(&local_header(name, crc.sum(), size, size, false))?;
        out.write_all(data.as_bytes())?;
        entries.push(Entry {
            name,
            crc: crc.sum(),
            size,
            compressed: size,
            offset,
            deflated: false,
        });
        Ok(())
    };
    stored(
        &mut out,
        &mut entries,
        "[Content_Types].xml",
        CONTENT_TYPES_XML,
    )?;
    stored(&mut out, &mut entries, "_rels/.rels", RELS_XML)?;
    let offset = zip32(out.written, "offset")?;
    out.write_all(&local_header("word/document.xml", 0, 0, 0, true))?;
    let start = out.written;
    let mut crc = Crc::new();
    let mut size = 0u64;
    let mut deflate = DeflateEncoder::new(&mut out, Compression::default());
    let mut emit = |deflate: &mut DeflateEncoder<&mut Counting<_>>, xml: &str| -> io::Result<()> {
        crc.update(xml.as_bytes());
        size += xml.len() as u64;
        deflate.write_all(xml.as_bytes())
    };
    let mut document = DocumentXml::new(fallback_rtl);
    for page in pages {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let xml = document.page(&page?);
        emit(&mut deflate, &xml)?;
    }
    if cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    let end = document.end();
    emit(&mut deflate, &end)?;
    deflate.finish()?;
    let compressed = zip32(out.written - start, "compressed size")?;
    let size = zip32(size, "entry size")?;
    let sum = crc.sum();
    out.write_all(&0x0807_4b50u32.to_le_bytes())?;
    out.write_all(&sum.to_le_bytes())?;
    out.write_all(&compressed.to_le_bytes())?;
    out.write_all(&size.to_le_bytes())?;
    entries.push(Entry {
        name: "word/document.xml",
        crc: sum,
        size,
        compressed,
        offset,
        deflated: true,
    });
    stored(
        &mut out,
        &mut entries,
        "word/_rels/document.xml.rels",
        DOCUMENT_RELS_XML,
    )?;
    stored(&mut out, &mut entries, "word/styles.xml", STYLES_XML)?;
    let central = zip32(out.written, "central directory offset")?;
    for entry in &entries {
        let mut h = Vec::new();
        h.extend(0x0201_4b50u32.to_le_bytes());
        h.extend(20u16.to_le_bytes());
        h.extend(20u16.to_le_bytes());
        h.extend((if entry.deflated { 0x08u16 } else { 0 }).to_le_bytes());
        h.extend((if entry.deflated { 8u16 } else { 0 }).to_le_bytes());
        h.extend([0u8; 4]);
        h.extend(entry.crc.to_le_bytes());
        h.extend(entry.compressed.to_le_bytes());
        h.extend(entry.size.to_le_bytes());
        h.extend((entry.name.len() as u16).to_le_bytes());
        h.extend([0u8; 12]);
        h.extend(entry.offset.to_le_bytes());
        h.extend(entry.name.as_bytes());
        out.write_all(&h)?;
    }
    let central_size = zip32(out.written - u64::from(central), "central directory size")?;
    let mut eocd = Vec::new();
    eocd.extend(0x0605_4b50u32.to_le_bytes());
    eocd.extend([0u8; 4]);
    eocd.extend((entries.len() as u16).to_le_bytes());
    eocd.extend((entries.len() as u16).to_le_bytes());
    eocd.extend(central_size.to_le_bytes());
    eocd.extend(central.to_le_bytes());
    eocd.extend([0u8; 2]);
    out.write_all(&eocd)?;
    out.flush()
}

#[cfg(test)]
#[path = "docx_tests.rs"]
pub(crate) mod tests;
