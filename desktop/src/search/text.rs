//! The searchable text of one PDF page, as Electron indexes it (M16, section
//! 8.1). A port of `readVisibleSearchProjection` in `packages/pdf-core`
//! (`pdfPageText.ts`, with `pdfTextItems.ts` for right-to-left repair and glyph
//! merging and `pdfSearchAlgorithms.ts` for joining, hyphenation and repeated
//! layers). The engine's matcher reports UTF-16 offsets into this text, so the
//! projection also keeps, for every UTF-16 unit, the source item and the
//! UTF-16 range in that item's printed text. Highlights use that map.
//!
//! `tests/fixtures/search-text.json` holds pages read by the engine and the
//! text the TypeScript produced for each of them. Two things differ on purpose:
//! a word may change its font ([`same_word`]), and a line's last hyphen stays
//! known ([`BROKEN_LINE`]).
use serde::Deserialize;
use std::collections::HashMap;
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

/// `SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES`: one page's text budget.
pub const MAX_PAGE_TEXT_BYTES: usize = 8 << 20;

#[derive(Deserialize, Clone, Copy, Default, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
    Ttb,
}

/// The engine's `text` reply content, as far as the projection reads it.
#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Content {
    pub items: Vec<Entry>,
    #[serde(default)]
    pub styles: HashMap<String, Style>,
    #[serde(flatten)]
    pub(crate) flags: crate::selection::TextFlags,
}

#[derive(Deserialize, Debug)]
#[serde(untagged)]
pub enum Entry {
    Item(Item),
    Marker {
        #[serde(rename = "type")]
        kind: String,
        id: Option<String>,
    },
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub str: String,
    /// Only the catalog requests the PDF's logical replacement for a painted span.
    #[serde(default)]
    pub actual_text: bool,
    #[serde(default)]
    pub dir: Direction,
    pub transform: Option<Vec<f64>>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub font_name: Option<String>,
    pub space_width: Option<f64>,
    #[serde(rename = "hasEOL", default)]
    pub has_eol: bool,
}

#[derive(Deserialize, Debug, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
pub struct Style {
    pub glyphless_font: bool,
    pub char_widths: HashMap<char, u16>,
    pub vertical: Option<bool>,
    pub ascent: Option<f64>,
    pub descent: Option<f64>,
}

/// The page's visible box (`view` of the engine's page reply).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewBox {
    pub x_min: f64,
    pub y_min: f64,
    pub x_max: f64,
    pub y_max: f64,
}

impl ViewBox {
    pub fn from_view(view: [f64; 4]) -> Self {
        let finite = |v: f64| if v.is_finite() { v } else { 0.0 };
        Self {
            x_min: finite(view[0]),
            y_min: finite(view[1]),
            x_max: finite(view[2]),
            y_max: finite(view[3]),
        }
    }

    fn usable(&self) -> bool {
        self.x_max - self.x_min > 0.0 && self.y_max - self.y_min > 0.0
    }
}

/// Where one UTF-16 unit of page text came from: an item (its index among
/// the reply's entries, markers included) and a UTF-16 range in its printed text.
/// A generated separator has an empty range where it was inserted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Source {
    pub entry: u32,
    pub start: u32,
    pub end: u32,
}

/// What a page contributes to the index.
#[derive(Debug, PartialEq)]
pub enum PageText {
    /// Text, flagged incomplete when the page also has unmapped glyphs.
    Text { text: String, incomplete: bool },
    /// The page could not supply searchable text within the page limit.
    Unavailable,
    /// The index reached its total text budget and ends here.
    OverBudget,
}

/// The projection with its source map, for highlights.
pub struct Mapped {
    pub text: String,
    /// One entry per UTF-16 unit of `text`.
    pub sources: Vec<Source>,
}

impl Mapped {
    /// `mapAssembledSearchablePageTextRange`: the source span of a hit.
    /// Returns the first and last sources it touches.
    pub fn range(&self, start: usize, end: usize) -> Option<(Source, Source)> {
        if end <= start || end > self.sources.len() {
            return None;
        }
        Some((self.sources[start], self.sources[end - 1]))
    }
}

// ---- Character classes, as JavaScript's `u`-mode regular expressions see them.

/// `\s`: ECMAScript WhiteSpace and LineTerminator.
pub(super) fn space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `\p{M}`.
fn mark(c: char) -> bool {
    c.general_category_group() == GeneralCategoryGroup::Mark
}

/// `\p{Zs}`.
fn space_separator(c: char) -> bool {
    c.general_category() == GeneralCategory::SpaceSeparator
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// `^\s*\S\p{M}*$`: one drawn glyph and the marks drawn on it.
fn glyph_run(text: &str) -> bool {
    let mut chars = text.chars().skip_while(|&c| space(c));
    match chars.next() {
        Some(c) if !space(c) => chars.all(mark),
        _ => false,
    }
}

fn starts_with_space(text: &str) -> bool {
    text.chars().next().is_some_and(space)
}

fn ends_with_mark(text: &str) -> bool {
    text.chars().next_back().is_some_and(mark)
}

/// `^(\p{M}+)([^\p{M}])` → `$2$1` for a right-to-left item.
fn restore_mark_order(text: &str, dir: Direction) -> String {
    if dir != Direction::Rtl {
        return text.to_owned();
    }
    let marks: usize = text
        .chars()
        .take_while(|&c| mark(c))
        .map(char::len_utf8)
        .sum();
    match text[marks..].chars().next() {
        Some(base) if marks > 0 => {
            let after = marks + base.len_utf8();
            format!("{base}{}{}", &text[..marks], &text[after..])
        }
        _ => text.to_owned(),
    }
}

// ---- Positioned items (`IPositionedPdfTextItem`).

#[derive(Clone, Debug)]
struct Positioned {
    text: String,
    actual_text: bool,
    height: Option<f64>,
    dir: Direction,
    line_after: bool,
    transform: Option<[f64; 6]>,
    width: Option<f64>,
    font: Option<String>,
    /// The source items this one holds and the text each contributes.
    parts: Vec<Part>,
}

#[derive(Clone, Debug)]
struct Part {
    entry: u32,
    /// The text this item contributes after repair.
    text: String,
}

impl Item {
    pub fn matrix(&self) -> Option<[f64; 6]> {
        self.transform.as_deref()?.try_into().ok()
    }
}

impl Positioned {
    fn new(entry: usize, item: &Item) -> Self {
        let transform = item.matrix();
        Self {
            text: item.str.clone(),
            actual_text: item.actual_text,
            height: item.height,
            dir: item.dir,
            line_after: item.has_eol,
            // `toPdfTextItem` keeps a transform of any length; a short one
            // still counts as present for `hasGlyphGeometry`.
            transform: transform.or(item.transform.as_ref().map(|_| [f64::NAN; 6])),
            width: item.width,
            font: item.font_name.clone(),
            parts: vec![Part {
                entry: entry as u32,
                text: item.str.clone(),
            }],
        }
    }

    fn geometry(&self) -> bool {
        self.transform.is_some() && self.width.is_some()
    }

    /// A mirrored right-to-left glyph, which advances leftwards.
    fn logical_rtl(&self) -> bool {
        self.dir == Direction::Rtl
            && self
                .transform
                .is_some_and(|[a, b, c, d, ..]| a * d - b * c < 0.0)
    }
}

/// `areAdjacentPdfGlyphs`: `current` starts where `previous` ends.
fn adjacent(previous: &Positioned, previous_text: &str, current: &Positioned) -> bool {
    if previous.line_after {
        return false;
    }
    if !previous.geometry() || !current.geometry() {
        return true;
    }
    let (Some(pw), Some(cw)) = (previous.width, current.width) else {
        return false;
    };
    if previous.font != current.font || !pw.is_finite() || !cw.is_finite() {
        return false;
    }
    let [a, b, _, vertical, px, py] = previous.transform.unwrap();
    let [.., cx, cy] = current.transform.unwrap();
    // `undefined` entries of a short transform fail as NaN here.
    if [a, b, vertical, px, py, cx, cy].iter().any(|v| v.is_nan()) {
        return false;
    }
    let scale = a.hypot(b);
    if !scale.is_finite() || scale <= f64::EPSILON {
        return false;
    }
    let expected_x = px + (a / scale) * pw;
    let expected_y = py + (b / scale) * pw;
    let tolerance = if ends_with_mark(previous_text) {
        0.75f64.max(vertical.abs() * 0.75)
    } else {
        0.75f64.max(pw * 0.2)
    };
    (cx - expected_x).hypot(cy - expected_y) <= tolerance
}

/// See `resolveCatalogSeparatorBetweenItems`. A replacement may be many
/// logical letters painted by one glyph. Use its painted advance, not its
/// string length, to decide whether the next item belongs to the same word.
fn touches_replacement(previous: &Positioned, current: &Positioned) -> bool {
    let tolerance = if ends_with_mark(&previous.text) {
        0.75
    } else {
        0.2
    };
    !previous.line_after
        && gap(previous, current).is_some_and(|(gap, em)| gap <= 0.75_f64.max(em * tolerance))
}

/// Whether `current` goes on with the word `previous` began. A word may change
/// its font, size or colour in the middle, so only the place on the page counts.
/// The engine writes a space of its own from about a tenth of an em.
fn same_word(previous: &Positioned, current: &Positioned) -> bool {
    if previous.line_after || previous.dir != current.dir {
        return false;
    }
    let mirrored = previous.logical_rtl();
    if mirrored != current.logical_rtl() {
        return false;
    }
    // Pieces of a right-to-left word follow each other leftwards. The place of
    // an unmirrored one is its left end, so the new piece has to end there.
    let (first, second) = if previous.dir == Direction::Rtl && !mirrored {
        (current, previous)
    } else {
        (previous, current)
    };
    // A sideways caption can start right at the end of a horizontal line.
    let (Some([a, b, ..]), Some([x, y, c, d, ..])) = (first.transform, second.transform) else {
        return false;
    };
    if a * x + b * y < 0.995 * a.hypot(b) * x.hypot(y) {
        return false;
    }
    let em = if second.dir == Direction::Ttb {
        x.hypot(y)
    } else {
        c.hypot(d)
    };
    gap(first, second).is_some_and(|(gap, first_em)| gap <= 0.1 * first_em.min(em))
}

/// How far `current` starts from where `previous` ends on its line, and the em
/// of `previous`.
fn gap(previous: &Positioned, current: &Positioned) -> Option<(f64, f64)> {
    if (previous.dir == Direction::Ttb) != (current.dir == Direction::Ttb) {
        return None;
    }
    let (Some([a, b, c, d, px, py]), Some([.., cx, cy])) = (previous.transform, current.transform)
    else {
        return None;
    };
    let vertical = previous.dir == Direction::Ttb;
    let advance = (if vertical {
        previous.height
    } else {
        previous.width
    })?;
    let scale = a.hypot(b);
    let em = if vertical { scale } else { c.hypot(d) };
    if !scale.is_finite() || !em.is_finite() || scale <= f64::EPSILON || em <= f64::EPSILON {
        return None;
    }
    let (x, y) = if vertical { (b, -a) } else { (a, b) };
    let gap = (cx - px - x / scale * advance).hypot(cy - py - y / scale * advance);
    Some((gap, em))
}

/// `restorePdfRtlItemTexts`: each item's text in logical order.
fn restore_rtl(items: &[Positioned]) -> Vec<String> {
    let texts: Vec<String> = items
        .iter()
        .map(|item| {
            if item.actual_text {
                item.text.clone()
            } else {
                restore_mark_order(&item.text, item.dir)
            }
        })
        .collect();
    // The engine can attach a word space to the first mirrored glyph.
    // Its separately drawn vowel still consumes the following advance.
    let advance = |i: usize| {
        let Some([previous, item, _]) = items.get(i..i + 3) else {
            return false;
        };
        !item.actual_text
            && !item.text.is_empty()
            && item.text.chars().all(|c| c == ' ')
            && previous.logical_rtl()
            && ends_with_mark(texts[i].trim_end_matches(' '))
            && glyph_run(&texts[i + 2])
            && !starts_with_space(&texts[i + 2])
            && (!item.geometry()
                || !previous.geometry()
                || item.width.unwrap() <= 0.75f64.max(previous.width.unwrap() * 1.25))
    };
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let text = &texts[i];
            if i > 0 && advance(i - 1) {
                return String::new();
            }
            if !item.actual_text
                && item.logical_rtl()
                && let Some((glyph, spaces)) = glyph_then_spaces(text)
                && let Some(next) = items.get(i + 1)
                && (advance(i)
                    || glyph_run(&texts[i + 1])
                        && !starts_with_space(&texts[i + 1])
                        && adjacent(item, text, next))
            {
                return format!("{spaces}{glyph}");
            }
            text.clone()
        })
        .collect()
}

/// `^(\S\p{M}*)(\s+)$`.
fn glyph_then_spaces(text: &str) -> Option<(&str, &str)> {
    let mut chars = text.char_indices();
    let (_, first) = chars.next()?;
    if space(first) {
        return None;
    }
    let glyph_end = text
        .char_indices()
        .skip(1)
        .find(|&(_, c)| !mark(c))
        .map_or(text.len(), |(i, _)| i);
    let rest = &text[glyph_end..];
    (!rest.is_empty() && rest.chars().all(space)).then(|| (&text[..glyph_end], rest))
}

/// `createPositionedPdfGlyphMerger`: joins a word's positioned glyphs.
fn merge(items: Vec<Positioned>, restored: Vec<String>) -> Vec<Positioned> {
    let mut merged = Vec::new();
    let mut pending: Option<(Positioned, bool)> = None;
    for (mut item, text) in items.into_iter().zip(restored) {
        if text.is_empty() && !item.text.is_empty() {
            continue;
        }
        let glyph = glyph_run(&text);
        if let Some((current, previous_glyph)) = &mut pending
            && !starts_with_space(&text)
            && (if current.actual_text || item.actual_text {
                touches_replacement(current, &item)
            } else {
                *previous_glyph
                    && glyph
                    && current.geometry()
                    && item.geometry()
                    && adjacent(current, &current.text, &item)
                    || same_word(current, &item)
            })
        {
            current.text.push_str(&text);
            current.line_after = item.line_after;
            current.transform = item.transform;
            current.width = item.width;
            current.height = item.height;
            current.actual_text = item.actual_text;
            current.dir = item.dir;
            current.font = item.font;
            *previous_glyph = glyph;
            let mut part = item.parts.pop().unwrap();
            part.text = text;
            current.parts.push(part);
            continue;
        }
        if let Some((done, _)) = pending.take() {
            merged.push(done);
        }
        item.parts[0].text = text.clone();
        item.text = text;
        pending = Some((item, glyph));
    }
    merged.extend(pending.map(|(item, _)| item));
    merged
}

/// `pdfTextItemIntersectsBox`, reached through `visibleSearchItemIntersects`.
fn intersects(item: &Item, view: &ViewBox, style: Option<&Style>) -> bool {
    if utf16_len(&item.str) == 1 {
        return true;
    }
    let (Some(transform), Some(width), Some(height)) = (&item.transform, item.width, item.height)
    else {
        return true;
    };
    let Some(vertical) = style.and_then(|style| style.vertical) else {
        return true;
    };
    let style = style.unwrap();
    let Ok([a, b, c, d, x, y]) = <[f64; 6]>::try_from(transform.as_slice()) else {
        return true;
    };
    if ![a, b, c, d, x, y].iter().all(|v| v.is_finite()) {
        return true;
    }
    let baseline = a.hypot(b);
    let font_height = c.hypot(d);
    let advance = if vertical { height } else { width };
    if baseline == 0.0 || font_height == 0.0 || !advance.is_finite() || advance <= 0.0 {
        return true;
    }
    let ux = if vertical { b } else { a } / baseline;
    let uy = if vertical { -a } else { b } / baseline;
    let metrics = [
        style.ascent.unwrap_or(0.0),
        1.0 + style.descent.unwrap_or(0.0),
    ];
    if !metrics.iter().all(|v| v.is_finite()) {
        return true;
    }
    let cross = font_height
        * metrics
            .iter()
            .flat_map(|v| [v.abs(), (v - 1.0).abs()])
            .fold(1.0f64, f64::max);
    let x_radius = uy.abs() * cross;
    let y_radius = ux.abs() * cross;
    let end_x = x + ux * advance;
    let end_y = y + uy * advance;
    if ![end_x, end_y, x_radius, y_radius]
        .iter()
        .all(|v| v.is_finite())
    {
        return true;
    }
    x.max(end_x) + x_radius >= view.x_min
        && x.min(end_x) - x_radius <= view.x_max
        && y.max(end_y) + y_radius >= view.y_min
        && y.min(end_y) - y_radius <= view.y_max
}

// ---- Serialization (`createSearchablePageTextSerializer`) with a source map.

#[derive(Default)]
struct Serializer {
    raw: String,
    /// One entry per UTF-16 unit of `raw`.
    sources: Vec<Source>,
    last: Option<char>,
    cursor: Source,
}

impl Serializer {
    fn generated(&mut self, c: char) {
        self.raw.push(c);
        self.sources.push(self.cursor);
        self.last = Some(c);
    }

    fn append(&mut self, item: &Positioned, printed: bool) {
        let first = item.text.chars().next();
        if !printed
            && let (Some(last), Some(first)) = (self.last, first)
            && !space(last)
            && !space(first)
            && !mark(first)
        {
            if let Some(part) = item.parts.first() {
                self.cursor = Source {
                    entry: part.entry,
                    start: 0,
                    end: 0,
                };
            }
            self.generated(' ');
        }
        for part in &item.parts {
            let mut offset = 0u32;
            for c in part.text.chars() {
                let units = c.len_utf16() as u32;
                for _ in 0..units {
                    self.sources.push(Source {
                        entry: part.entry,
                        start: offset,
                        end: offset + units,
                    });
                }
                offset += units;
                self.raw.push(c);
                self.last = Some(c);
            }
            self.cursor = Source {
                entry: part.entry,
                start: offset,
                end: offset,
            };
        }
        if item.line_after && (printed || self.last != Some('\n') || item.text.is_empty()) {
            self.generated('\n');
        }
    }
}

/// Stands where a hyphen ended a line. Whether that hyphen belongs to the word
/// ("COVID-/19") or only broke it ("exam-/ple") cannot be seen, so the engine
/// finds both readings. Soft hyphens of the page itself are left out.
pub const BROKEN_LINE: char = '\u{ad}';

/// `text` for the eye: the halves of a word broken at a line's end joined.
pub fn joined(text: &str) -> String {
    text.replace(BROKEN_LINE, "")
}

/// Joins broken lines, `SEARCH_LINE_HYPHENATION` of the predecessor:
/// A soft hyphen also consumes a following line break. Only a hard hyphen leaves
/// [`BROKEN_LINE`]. Returns the UTF-16 units and the offset each comes from.
fn join_lines(text: &str) -> (Vec<u16>, Vec<usize>) {
    let gap = |c: char| c == '\t' || space_separator(c);
    let mut units = Vec::with_capacity(text.len());
    let mut origins = Vec::with_capacity(text.len());
    let mut at = 0;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        let next = if matches!(c, '-' | '\u{ad}') {
            let line = after.trim_start_matches(gap);
            line.strip_prefix("\r\n")
                .or_else(|| line.strip_prefix(['\r', '\n']))
                .map(|next| next.trim_start_matches(gap))
        } else {
            None
        };
        if let Some(next) = next {
            if c == '-' {
                units.push(BROKEN_LINE as u16);
                origins.push(at);
            }
            at += utf16_len(&rest[..rest.len() - next.len()]);
            rest = next;
            continue;
        }
        if c != '\u{ad}' {
            for (i, unit) in c.encode_utf16(&mut [0; 2]).iter().enumerate() {
                units.push(*unit);
                origins.push(at + i);
            }
        }
        at += c.len_utf16();
        rest = after;
    }
    (units, origins)
}

fn repeated_length(units: &[u16], in_place: impl Fn(usize) -> bool) -> usize {
    const MIN_SEGMENT: usize = 48;
    const MIN_TWO_COPY_SEGMENT: usize = 160;
    const MAX_COPIES: usize = 16;
    let length = units.len();
    let max_repeat = MAX_COPIES.min(length / MIN_SEGMENT);
    for repeat in (2..=max_repeat).rev() {
        if !length.is_multiple_of(repeat) {
            continue;
        }
        let segment = length / repeat;
        let min = if repeat == 2 {
            MIN_TWO_COPY_SEGMENT
        } else {
            MIN_SEGMENT
        };
        if segment < min {
            continue;
        }
        let first = &units[..segment];
        if units.chunks(segment).all(|copy| copy == first) && in_place(segment) {
            return segment;
        }
    }
    length
}

/// Joins items into page text: separators, hyphenation and repeated layers.
fn assemble(items: &[Positioned], entries: &[Entry], printed: bool) -> Mapped {
    let mut serializer = Serializer::default();
    for item in items {
        serializer.append(item, printed);
    }
    let (mut units, mut sources) = if printed {
        (serializer.raw.encode_utf16().collect(), serializer.sources)
    } else {
        let (units, origins) = join_lines(&serializer.raw);
        (
            units,
            origins
                .into_iter()
                .map(|offset| serializer.sources[offset])
                .collect(),
        )
    };
    // Equal words are not evidence of a second layer. Match the source
    // ranges and placements of all the items, not just the first line.
    let kept = repeated_length(&units, |segment| {
        let mut last_pair = None;
        for (a, b) in sources.iter().zip(&sources[segment..]) {
            if a.start != b.start || a.end != b.end {
                return false;
            }
            if a.start == a.end || last_pair == Some((a.entry, b.entry)) {
                continue;
            }
            let (Entry::Item(left), Entry::Item(right)) =
                (&entries[a.entry as usize], &entries[b.entry as usize])
            else {
                return false;
            };
            if a.entry == b.entry
                || left.transform.as_deref().is_none_or(|t| t.len() != 6)
                || left.transform != right.transform
                || left.width != right.width
                || left.height != right.height
                || left.dir != right.dir
            {
                return false;
            }
            last_pair = Some((a.entry, b.entry));
        }
        last_pair.is_some()
    });
    units.truncate(kept);
    sources.truncate(kept);
    Mapped {
        text: String::from_utf16(&units).unwrap_or_else(|_| String::from_utf16_lossy(&units)),
        sources,
    }
}

impl Content {
    /// Emit each printed span in engine order. Until the first RTL item or
    /// return to the first glyph, the literal prefix is already final.
    pub fn printed(
        &self,
        mut visit: impl FnMut(usize, &Entry, usize, &str) -> Result<(), String>,
    ) -> Result<String, String> {
        let mut first = None;
        let mut text = String::new();
        let mut projection = None;
        let mut offset = 0;
        for (index, entry) in self.items.iter().enumerate() {
            let Entry::Item(item) = entry else {
                visit(index, entry, offset, "")?;
                continue;
            };
            if projection.is_none()
                && (item.dir == Direction::Rtl
                    || first.is_some() && first == item.transform.as_ref())
            {
                projection = Some(project(self, None).map(|page| {
                    text = page.text;
                    page.sources
                }));
            }
            if !item.str.is_empty() {
                first = first.or(item.transform.as_ref());
            }
            // Repair reorders a glyph and its marks without changing their
            // byte count. Advance spaces and duplicate runs disappear whole.
            let start = offset;
            if let Some(Ok(sources)) = &projection {
                let at = sources.partition_point(|s| (s.entry as usize) < index);
                let Some(source) = sources.get(at) else {
                    continue;
                };
                if source.entry as usize == index && source.start != source.end {
                    offset += item.str.len();
                }
            } else {
                text.push_str(&item.str);
                offset = text.len();
                if item.has_eol {
                    text.push('\n');
                }
            }
            visit(index, entry, start, &text[start..offset])?;
            offset += usize::from(item.has_eol);
        }
        Ok(text)
    }
}

/// With a view, index visible text. Without one, keep the reader's printed
/// separators and line endings, including hyphens, for whole-page reading.
pub fn project(content: &Content, view: impl Into<Option<ViewBox>>) -> Result<Mapped, PageText> {
    let view = view.into();
    let printed = view.is_none();
    let view = view.filter(ViewBox::usable);
    let mut accepted: Vec<Positioned> = Vec::new();
    let mut bytes = 0usize;
    for (entry, item) in content.items.iter().enumerate() {
        let Entry::Item(item) = item else { continue };
        if let Some(view) = &view
            && !intersects(
                item,
                view,
                item.font_name.as_ref().and_then(|f| content.styles.get(f)),
            )
        {
            if item.has_eol
                && let Some(last) = accepted.last_mut()
            {
                last.line_after = true;
            }
            continue;
        }
        bytes += item.str.len() + usize::from(item.has_eol);
        if bytes > MAX_PAGE_TEXT_BYTES {
            return Err(PageText::Unavailable);
        }
        accepted.push(Positioned::new(entry, item));
    }
    let restored = restore_rtl(&accepted);
    if printed {
        for (item, text) in accepted.iter_mut().zip(restored) {
            item.parts[0].text = text;
        }
        return Ok(assemble(&accepted, &content.items, true));
    }
    Ok(assemble(&merge(accepted, restored), &content.items, false))
}

/// The page's index entry.
pub fn page_text(content: Option<&Content>, view: ViewBox) -> PageText {
    let Some(content) = content else {
        return PageText::Unavailable;
    };
    let mapped = match project(content, view) {
        Ok(mapped) => mapped,
        Err(over) => return over,
    };
    let incomplete = content.flags.incomplete();
    if incomplete && mapped.text.chars().all(space) {
        return PageText::Unavailable;
    }
    if mapped.text.len() > MAX_PAGE_TEXT_BYTES {
        return PageText::Unavailable;
    }
    PageText::Text {
        text: mapped.text,
        incomplete,
    }
}

/// `normalizeExtractedPageText` over a pure EVB OCR layer's lines, which
/// Electron indexes instead of the positioned items on an uncropped page.
pub fn ocr_lines_text<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let joined = lines.collect::<Vec<_>>().join("\n");
    let stripped: String = joined
        .chars()
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    normalize(stripped.trim_matches(space))
}

/// `normalizeSearchablePageText` of text read as one item.
pub fn normalize(text: &str) -> String {
    let (units, _) = join_lines(text);
    String::from_utf16_lossy(&units)
}

/// DjVu page text as it is printed: zones joined with a line break between
/// lines and a space within one (`buildParsedTextPage` in
/// `electron/features/djvu`), with each zone's UTF-16 span of the page text.
pub fn djvu_text(zones: &[(Option<i64>, &str)], fallback: &str) -> (String, Vec<(usize, usize)>) {
    let mut raw = String::new();
    let mut last: Option<char> = None;
    let mut spans = Vec::new();
    let mut length = 0usize;
    let push = |raw: &mut String, last: &mut Option<char>, text: &str, length: &mut usize| {
        if let Some(c) = text.chars().next_back() {
            *last = Some(c);
        }
        raw.push_str(text);
        *length += utf16_len(text);
    };
    let zones: Vec<_> = zones.iter().filter(|(_, text)| !text.is_empty()).collect();
    let items: Vec<(&str, u8)> = if zones.is_empty() {
        let cleaned = fallback.trim_end_matches(space);
        if cleaned.is_empty() {
            Vec::new()
        } else {
            vec![(cleaned, 0)]
        }
    } else {
        zones
            .iter()
            .enumerate()
            .map(|(i, (line, text))| {
                let separator = match zones.get(i + 1) {
                    Some((next, _)) if line.is_some() && next != line => 2,
                    Some(_) => 1,
                    None => 0,
                };
                (*text, separator)
            })
            .collect()
    };
    for (text, separator) in &items {
        let first = text.chars().next();
        if let (Some(l), Some(f)) = (last, first)
            && !space(l)
            && !space(f)
            && !mark(f)
        {
            push(&mut raw, &mut last, " ", &mut length);
        }
        let start = length;
        push(&mut raw, &mut last, text, &mut length);
        spans.push((start, length));
        match separator {
            2 if last != Some('\n') => push(&mut raw, &mut last, "\n", &mut length),
            1 if last.is_some_and(|c| !space(c)) => push(&mut raw, &mut last, " ", &mut length),
            _ => {}
        }
    }
    (raw, spans)
}

// Character leaves do not carry word boundaries. Consume them in order
// against the full text, allowing only separators between leaves. If a
// non-separator cannot be accounted for, no box on the page is trusted.
pub fn djvu_character_text(
    zones: &[(Option<i64>, &str)],
    raw: &str,
) -> (String, Vec<(usize, usize)>) {
    let raw = raw.replace(['\x0b', '\x1d', '\x1f'], "\n");
    let raw = raw.trim_end_matches(space);
    let mut remaining = raw;
    let mut offset = 0;
    let mut spans = Vec::with_capacity(zones.len());
    for &(_, leaf) in zones.iter().filter(|(_, text)| !text.is_empty()) {
        let trimmed = remaining.trim_start_matches(space);
        offset += utf16_len(&remaining[..remaining.len() - trimmed.len()]);
        let Some(rest) = trimmed.strip_prefix(leaf) else {
            return (raw.to_owned(), Vec::new());
        };
        let end = offset + utf16_len(leaf);
        spans.push((offset, end));
        offset = end;
        remaining = rest;
    }
    if !remaining.is_empty() {
        spans.clear();
    }
    (raw.to_owned(), spans)
}

/// The text search reads for a DjVu page, with the spans moved into it.
pub fn djvu_search_text(raw: &str, spans: &[(usize, usize)]) -> (String, Vec<(usize, usize)>) {
    // Hyphenation moves later offsets; DjVu highlights
    // map zones by their spans in the joined text.
    let (units, origins) = join_lines(raw);
    let shift = |offset: usize| origins.partition_point(|&origin| origin < offset);
    let text = String::from_utf16_lossy(&units);
    let total = units.len();
    let spans = spans
        .iter()
        .map(|&(s, e)| (shift(s), shift(e).min(total)))
        .map(|(s, e)| if s < e { (s, e) } else { (0, 0) })
        .collect();
    (text, spans)
}
