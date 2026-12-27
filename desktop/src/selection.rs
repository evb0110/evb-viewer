//! PDF page selection. Keep one inventory with the accepted text identity
//! (document revision, page and extraction options). A view rotation or zoom
//! changes only the projection. The session owns generation checks and must
//! discard outstanding reads when the page is retired: text replies carry no
//! page number. Search must index this same string to use its offsets here.
//!
//! Logical order is the engine's item order with hasEOL breaks. The current
//! protocol has no separate column order, OCR dehyphenation map or shaped
//! cluster positions. Missing advances make a run indivisible. Otherwise
//! horizontal advances are fitted to the run, and vertical text whose extent
//! matches full em cells uses that grid. These are selection bands, not ink
//! bounds or a reconstruction of arbitrary PDF glyph positioning.
pub(crate) mod copy;
mod geometry;
pub(crate) mod hyphen;
pub(crate) mod layer;
mod marked;
#[cfg(test)]
pub(crate) mod tests;

/// Whether the reader reported that any signs on a page are missing or unmapped.
pub(crate) const fn is_incomplete_flags(
    has_unmapped_text: bool,
    has_unsupported_actual_text: bool,
    has_uncounted_text: bool,
    unmapped_glyphs: Option<usize>,
) -> bool {
    has_unmapped_text
        || has_unsupported_actual_text
        || has_uncounted_text
        || matches!(unmapped_glyphs, Some(n) if n > 0)
}

use geometry::Run;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, ops::Range};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use unicode_segmentation::UnicodeSegmentation;

/// The external-link policy for PDF links and bookmarks, matching Stable's
/// `inspectAllowedExternalUrl`. Hand only the parsed URL to the platform.
pub(crate) fn external_url(raw: &str) -> Option<url::Url> {
    let url = url::Url::parse(raw.trim()).ok()?;
    matches!(url.scheme(), "http" | "https" | "mailto").then_some(url)
}

/// Matches the selectable text layer. In particular, keep presentation
/// ligatures and omit annotation appearances from the underlying page text.
pub fn text_query(page: u32) -> Value {
    json!({
        "kind": "text", "pageNumber": page, "includeGlyphlessFonts": true,
        "options": {
            "includeMarkedContent": true, "disableNormalization": true,
            "textBox": "view", "omitUnmappedText": true, "includeCharMetrics": true
        }
    })
}

/// The same for a page of a DjVu: its text layer, each word with its box.
pub fn djvu_text_query(page: u32) -> Value {
    json!({"op": "page-text", "pageNumber": page, "includeZones": true})
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Data {
    Text { content: Option<Content> },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Content {
    items: Vec<Entry>,
    styles: HashMap<String, Style>,
    #[serde(default)]
    has_unmapped_text: bool,
    #[serde(default)]
    has_unsupported_actual_text: bool,
    #[serde(default)]
    has_uncounted_text: bool,
    #[serde(default)]
    unmapped_glyphs: Option<usize>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Item(Item),
    Marker {
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        id: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    str: String,
    dir: Direction,
    transform: [f64; 6],
    width: f64,
    height: f64,
    font_name: Option<String>,
    space_width: Option<f64>,
    #[serde(rename = "hasEOL")]
    has_eol: bool,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Ltr,
    Rtl,
    Ttb,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Style {
    #[serde(default)]
    glyphless_font: bool,
    ascent: Option<f64>,
    descent: Option<f64>,
    #[serde(default)]
    char_widths: HashMap<char, u16>,
}

/// One logical offset, measured in the two encodings at the same boundary.
struct Stop {
    utf16: usize,
    byte: usize,
}

#[cfg(test)]
thread_local! {
    /// Ranges whose text and quads were made on this thread.
    static SELECTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub struct Inventory {
    text: String,
    stops: Vec<Stop>,
    runs: Vec<Run>,
    incomplete: bool,
    /// Marked content by id (`p5R_mc0`): the logical UTF-8 range it holds.
    marked: HashMap<String, Range<usize>>,
    /// The reply as search reads it, until the page's view box is known.
    content: Option<Box<crate::search::text::Content>>,
    /// The page's searchable text and its map onto this inventory (M16).
    search: Option<crate::search::text::Mapped>,
    /// Set for a DjVu page, whose runs are its text zones.
    zones: Option<Box<Zones>>,
}

/// How search reads a DjVu page's text zones.
struct Zones {
    text: Vec<u16>,
    /// Each run's span of `text`, in order. Empty for text that search leaves out.
    found: Vec<(usize, usize)>,
    /// The raw image's size, until the runs are placed on the page.
    unplaced: Option<(f64, f64)>,
}

/// The engine's page-local occurrence, including its independent ordinal.
/// Two normalized hits in the same source ligature can have identical extents.
#[derive(Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Occurrence {
    pub page_match_index: usize,
    pub start_offset: usize,
    pub end_offset: usize,
}

#[derive(Debug, PartialEq)]
pub struct Selection<'a> {
    pub text: &'a str,
    pub bytes: Range<usize>,
    pub utf16: Range<usize>,
    pub page_match_index: Option<usize>,
    /// PDF user space in text-relative TL, TR, BL, BR order. Preserve
    /// disjoint spans even if an annotation writer coalesces by line.
    pub quads: Vec<[f64; 8]>,
}

impl Selection<'_> {
    /// Pass M05's unrounded page_transform, including the crop and UserUnit.
    pub fn project(&self, matrix: [f64; 6]) -> Vec<[f64; 8]> {
        project(&self.quads, matrix).collect()
    }
}

fn project(quads: &[[f64; 8]], [a, b, c, d, e, f]: [f64; 6]) -> impl Iterator<Item = [f64; 8]> {
    quads.iter().copied().map(move |mut quad| {
        for point in quad.as_chunks_mut::<2>().0 {
            let (x, y) = (point[0], point[1]);
            point[0] = a * x + c * y + e;
            point[1] = b * x + d * y + f;
        }
        quad
    })
}

impl Inventory {
    /// Decode the data field of an accepted readViewerData reply. A declined
    /// extraction (null content) is distinct from a successful image-only page.
    pub fn from_data(data: Value) -> Result<Self, String> {
        if data["op"] == "page-text" {
            return Ok(Self::from_djvu(&data["value"]));
        }
        let searchable = serde_json::from_value(data["content"].clone()).ok();
        let Data::Text { content } = serde_json::from_value(data).map_err(|e| e.to_string())?;
        let content = content.ok_or("The engine declined text extraction")?;
        let mut text = String::new();
        let mut runs = Vec::new();
        let mut marked = HashMap::new();
        let mut open: Vec<(Option<String>, usize)> = Vec::new();
        let fallback = Style::default();
        let bands = geometry::ocr_bands(&content.items, &content.styles);
        for (index, entry) in content.items.into_iter().enumerate() {
            let item = match entry {
                Entry::Item(item) => item,
                Entry::Marker { kind, id } => {
                    if kind.starts_with("beginMarkedContent") {
                        open.push((id, text.len()));
                    } else if kind == "endMarkedContent"
                        && let Some((Some(id), start)) = open.pop()
                    {
                        marked.entry(id).or_insert(start..text.len());
                    }
                    continue;
                }
            };
            let style = item
                .font_name
                .as_ref()
                .and_then(|name| content.styles.get(name))
                .unwrap_or(&fallback);
            if !item.str.is_empty() {
                runs.push(Run::new(
                    index,
                    text.len(),
                    &item,
                    style,
                    bands.get(index).copied().flatten(),
                ));
                text.push_str(&item.str);
            }
            if item.has_eol {
                text.push('\n');
            }
        }
        Ok(Self {
            stops: stops(&text),
            text,
            runs,
            incomplete: is_incomplete_flags(
                content.has_unmapped_text,
                content.has_unsupported_actual_text,
                content.has_uncounted_text,
                content.unmapped_glyphs,
            ),
            marked,
            content: searchable.map(Box::new),
            search: None,
            zones: None,
        })
    }

    /// A DjVu page's text zones, one run each, in raw image pixels.
    fn from_djvu(value: &Value) -> Self {
        let read = crate::search::djvu_zones(value);
        // The format's own marks for the end of a column, region and paragraph.
        let text = read.printed.replace(['\x0b', '\x1d', '\x1f'], "\n");
        let mut found = Vec::with_capacity(read.zones.len());
        let mut last = 0;
        let runs = read
            .zones
            .into_iter()
            .enumerate()
            .map(|(index, zone)| {
                let (start, end) = zone.found;
                // Keep the spans in order for the binary search in `zone_quads`.
                found.push(if start < end {
                    (start, end)
                } else {
                    (last, last)
                });
                last = last.max(end);
                Run::zone(index, zone.printed.clone(), &text[zone.printed], zone.rect)
            })
            .collect();
        Self {
            stops: stops(&text),
            text,
            runs,
            incomplete: false,
            marked: HashMap::new(),
            content: None,
            search: None,
            zones: Some(Box::new(Zones {
                text: read.text.encode_utf16().collect(),
                found,
                unplaced: Some(read.size),
            })),
        }
    }

    /// Places a DjVu page's zones on the page with the visible box `view`, which shows its image
    /// turned by `turn` degrees. Zones measured on an image of another size are not trusted: the
    /// text stays, without places.
    pub fn place_zones(&mut self, view: [f64; 4], turn: u16) {
        let Some(zones) = &mut self.zones else {
            return;
        };
        let Some((width, height)) = zones.unplaced.take() else {
            return;
        };
        let turned = if turn.is_multiple_of(180) {
            (width, height)
        } else {
            (height, width)
        };
        if turned != (view[2] - view[0], view[3] - view[1]) {
            self.runs.clear();
            zones.found.clear();
            return;
        }
        for run in &mut self.runs {
            run.turn(turn, (width, height));
        }
    }

    /// The boxes of the zones a match in a DjVu page meets, when the page reads as the index read
    /// it. `None` for a PDF page.
    fn zone_quads(&self, hit: &crate::search::Hit) -> Option<Vec<[f64; 8]>> {
        let zones = self.zones.as_ref()?;
        let (start, end) = (hit.start_offset, hit.end_offset);
        if !hit
            .excerpt
            .matched
            .encode_utf16()
            .eq(zones.text.get(start..end)?.iter().copied())
        {
            return None;
        }
        let first = zones.found.partition_point(|span| span.1 <= start);
        let mut quads = Vec::new();
        for (run, span) in self.runs[first..].iter().zip(&zones.found[first..]) {
            if span.0 >= end {
                break;
            }
            if span.0 < span.1 {
                run.append_quads(&run.bytes, &mut quads).ok()?;
            }
        }
        (!quads.is_empty()).then_some(quads)
    }

    /// A DjVu names boxes for whole words or lines, never for a part of one. A selection takes
    /// every zone it touches whole.
    fn whole_zones(&self, bytes: Range<usize>) -> Range<usize> {
        if self.zones.is_none() || bytes.is_empty() {
            return bytes;
        }
        let first = self
            .runs
            .partition_point(|run| run.bytes.end <= bytes.start);
        let after = self.runs.partition_point(|run| run.bytes.start < bytes.end);
        let start = self
            .runs
            .get(first)
            .map_or(bytes.start, |run| run.bytes.start.min(bytes.start));
        let end = after
            .checked_sub(1)
            .map_or(bytes.end, |last| self.runs[last].bytes.end.max(bytes.end));
        // A zone may start with a mark that belongs to the letter before it.
        let floor = self.stops.partition_point(|stop| stop.byte <= start) - 1;
        let ceil = self.stops.partition_point(|stop| stop.byte < end);
        self.stops[floor].byte..self.stops.get(ceil).map_or(end, |stop| stop.byte)
    }

    /// Builds the search map once the page's view box is known.
    pub fn index_search(&mut self, view: [f64; 4]) {
        use crate::search::text::{ViewBox, project};
        if let Some(content) = self.content.take() {
            self.search = project(&content, ViewBox::from_view(view)).ok();
        }
    }

    fn utf16_at_byte(&self, byte: usize) -> Option<usize> {
        self.stops
            .binary_search_by_key(&byte, |s| s.byte)
            .ok()
            .map(|i| self.stops[i].utf16)
    }

    /// The logical UTF-16 offset of a UTF-16 offset inside one item.
    fn item_offset(&self, entry: usize, unit: usize) -> Option<usize> {
        let run = self.runs.binary_search_by_key(&entry, |run| run.index);
        let start = self.runs[run.ok()?].bytes.start;
        // Every match in view asks on every frame, so count from the nearest
        // stop: an item can begin inside a grapheme, but never far into one.
        let stop = self.stops.partition_point(|stop| stop.byte <= start);
        let stop = &self.stops[stop.checked_sub(1)?];
        Some(stop.utf16 + self.text[stop.byte..start].encode_utf16().count() + unit)
    }

    /// Where a logical UTF-16 offset stands in the page's searchable text, which
    /// leaves out such things as the hyphen of a broken word.
    pub(crate) fn searchable_offset(&self, offset: usize) -> usize {
        if let Some(zones) = &self.zones {
            // A selection starts with a zone, whose place in the search text is known.
            let byte = self.stops[self.stops.partition_point(|stop| stop.utf16 <= offset) - 1].byte;
            return self
                .runs
                .iter()
                .zip(&zones.found)
                .find(|(run, span)| run.bytes.end > byte && span.0 < span.1)
                .map_or(offset, |(_, span)| span.0);
        }
        let Some(search) = &self.search else {
            return offset;
        };
        let mut starts = HashMap::with_capacity(self.runs.len());
        let (mut byte, mut utf16) = (0, 0);
        for run in &self.runs {
            utf16 += self.text[byte..run.bytes.start].encode_utf16().count();
            byte = run.bytes.start;
            starts.insert(run.index, utf16);
        }
        let ends = |source: &crate::search::text::Source| {
            let end = starts.get(&(source.entry as usize))? + source.end as usize;
            (source.end > source.start).then_some(end)
        };
        // The index may read the page in another order than the text layer.
        search
            .sources
            .iter()
            .enumerate()
            .filter_map(|(unit, source)| Some((ends(source)?, unit)))
            .filter(|&(end, _)| end > offset)
            .min()
            .map_or(search.sources.len(), |(_, unit)| unit)
    }

    /// Map this result window through the displayed page's source spans
    /// to grapheme-aligned UTF-16 offsets.
    pub(crate) fn visual_hit_range(
        &self,
        visuals: &crate::search::visual::Visuals,
        query: &crate::search::Query,
        results: &[crate::search::Hit],
        hit: &crate::search::Hit,
    ) -> Option<(usize, usize)> {
        let search = self.search.as_ref()?;
        let (start, end) = visuals.range(&search.text, query, results, hit)?;
        let (first, last) = search.range(start, end)?;
        let from = self.item_offset(first.entry as usize, first.start as usize)?;
        let to = self.item_offset(last.entry as usize, last.end as usize)?;
        let floor = self
            .stops
            .partition_point(|s| s.utf16 <= from)
            .checked_sub(1)?;
        let ceil = self.stops.partition_point(|s| s.utf16 < to);
        Some((self.stops[floor].utf16, self.stops.get(ceil)?.utf16))
    }

    /// Permanent marks must agree with the indexed occurrence, including its surroundings.
    /// The Assistant asks for text already clipped to the page view.
    pub(crate) fn markup_quads(&mut self, hit: &crate::search::Hit) -> Option<Vec<[f64; 8]>> {
        self.index_search([0.; 4]);
        let search = self.search.as_ref()?;
        let units: Vec<_> = search.text.encode_utf16().collect();
        if !crate::search::visual::exact_hit(&units, hit, true) {
            return None;
        }
        let (first, last) = search.range(hit.start_offset, hit.end_offset)?;
        let from = self.item_offset(first.entry as usize, first.start as usize)?;
        let to = self.item_offset(last.entry as usize, last.end as usize)?;
        if from >= to {
            return None;
        }
        // Without metrics, a partial run has no reliable permanent boundaries.
        let quads = self.match_quads(from, to, true)?;
        (!quads.is_empty()).then_some(quads)
    }

    /// The word around a logical UTF-16 offset, as a double click selects it.
    pub fn word_at(&self, offset: usize) -> (usize, usize) {
        let Some(byte) = self
            .stops
            .iter()
            .find(|s| s.utf16 == offset)
            .map(|s| s.byte)
        else {
            return (offset, offset);
        };
        for (start, word) in self.text.split_word_bound_indices() {
            let end = start + word.len();
            if (start..end).contains(&byte) || (end == byte && end == self.text.len()) {
                if word.chars().all(char::is_whitespace) && end != byte {
                    break;
                }
                return (
                    self.utf16_at_byte(start).unwrap_or(offset),
                    self.utf16_at_byte(end).unwrap_or(offset),
                );
            }
        }
        (offset, offset)
    }

    /// The line around a logical offset, as a triple click selects it.
    pub fn line_at(&self, offset: usize) -> (usize, usize) {
        let byte = self
            .stops
            .iter()
            .find(|s| s.utf16 == offset)
            .map_or(0, |s| s.byte);
        let start = self.text[..byte].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[byte..]
            .find('\n')
            .map_or(self.text.len(), |i| byte + i);
        (
            self.utf16_at_byte(start).unwrap_or(0),
            self.utf16_at_byte(end).unwrap_or(offset),
        )
    }

    pub fn end_offset(&self) -> usize {
        self.stops.last().map_or(0, |s| s.utf16)
    }

    /// The text and selection quads of one marked-content id.
    pub fn marked(&self, id: &str) -> Option<Selection<'_>> {
        let bytes = self.marked.get(id)?;
        let start = self.utf16_at_byte(bytes.start)?;
        let end = self.utf16_at_byte(bytes.end)?;
        self.select(start, end).ok()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The words inside PDF rectangles, in the order of the text.
    fn words_in(&self, rects: &[[f64; 4]]) -> String {
        let mut covered: Vec<_> = self
            .runs
            .iter()
            .flat_map(|run| run.bytes_in(rects))
            .collect();
        covered.sort_by_key(|bytes| bytes.start);
        let mut words = String::new();
        let mut end = None;
        for bytes in covered {
            if end.is_some_and(|end| end != bytes.start) {
                words.push(' ');
            }
            end = Some(bytes.end);
            words.push_str(&self.text[bytes]);
        }
        words.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    pub fn incomplete(&self) -> bool {
        self.incomplete
    }

    /// Source item indices (including intervening marked content) and
    /// their logical UTF-8 ranges in page text, in engine order.
    #[cfg(test)]
    pub fn items(&self) -> impl Iterator<Item = (usize, Range<usize>)> + '_ {
        self.runs.iter().map(|run| (run.index, run.bytes.clone()))
    }

    /// Resolve a PDF-space pointer to the nearer logical UTF-16 boundary. Beside a line, in its band,
    /// the nearest run's edge answers; outside all text bands the pointer selects nothing.
    pub fn hit(&self, point: [f64; 2]) -> Option<usize> {
        self.boundary(point)
            .map(|(index, _)| self.stops[index].utf16)
    }

    /// Resolve a PDF-space drag endpoint even when released in a margin, below the last line,
    /// or in a gap between lines, clamping to the nearest text boundary in the direction of
    /// the drag relative to `anchor_ref`.
    pub fn clamp_drag(&self, point: [f64; 2], anchor_ref: usize) -> usize {
        if let Some(offset) = self.hit(point) {
            return offset;
        }
        let mut any = false;
        let mut all_below = true; // every run is above `point` (point is below all text)
        let mut all_above = true; // every run is below `point` (point is above all text)
        let mut best_above: Option<(f64, f64, usize)> = None;
        let mut best_below: Option<(f64, f64, usize)> = None;
        for run in &self.runs {
            let Some((dy, dx, run_above)) = run.drag_relation(point) else {
                continue;
            };
            any = true;
            if run_above {
                all_above = false;
                let better = best_above.is_none_or(|(bdy, bdx, bend)| {
                    if dy + 1.0 < bdy {
                        true
                    } else if bdy + 1.0 < dy {
                        false
                    } else if (dx - bdx).abs() > 1.0 {
                        dx < bdx
                    } else {
                        run.bytes.end > bend
                    }
                });
                if better {
                    best_above = Some((dy, dx, run.bytes.end));
                }
            } else {
                all_below = false;
                let better = best_below.is_none_or(|(bdy, bdx, bstart)| {
                    if dy + 1.0 < bdy {
                        true
                    } else if bdy + 1.0 < dy {
                        false
                    } else if (dx - bdx).abs() > 1.0 {
                        dx < bdx
                    } else {
                        run.bytes.start < bstart
                    }
                });
                if better {
                    best_below = Some((dy, dx, run.bytes.start));
                }
            }
        }
        if !any {
            return 0;
        }
        if all_above {
            return 0;
        }
        if all_below {
            return self.end_offset();
        }
        let stop_at = |byte: usize, end: bool| {
            let index = match self.stops.binary_search_by_key(&byte, |s| s.byte) {
                Ok(i) => i,
                Err(i) if end => i.min(self.stops.len().saturating_sub(1)),
                Err(i) => i.saturating_sub(1),
            };
            self.stops.get(index).map_or(0, |s| s.utf16)
        };
        match (best_above, best_below) {
            (Some((ady, _, a_end)), Some((bdy, _, b_start))) => {
                let above_offset = stop_at(a_end, true);
                let below_offset = stop_at(b_start, false);
                if anchor_ref <= above_offset {
                    above_offset
                } else if anchor_ref >= below_offset {
                    below_offset
                } else if ady <= bdy {
                    above_offset
                } else {
                    below_offset
                }
            }
            (Some((_, _, a_end)), None) => stop_at(a_end, true),
            (None, Some((_, _, b_start))) => stop_at(b_start, false),
            (None, None) => 0,
        }
    }

    /// The start of the letter under the pointer, or of the nearest one beside a line. A double
    /// click on the right half of a word's last letter means that word, not what follows it.
    pub fn letter_at(&self, point: [f64; 2]) -> Option<usize> {
        self.boundary(point)
            .map(|(index, end)| self.stops[index.saturating_sub(usize::from(end))].utf16)
    }

    /// The nearer boundary, and whether it ends the letter under the pointer.
    fn boundary(&self, point: [f64; 2]) -> Option<(usize, bool)> {
        let (byte, end) = self
            .runs
            .iter()
            .find_map(|run| run.hit(point))
            .or_else(|| {
                self.runs
                    .iter()
                    .filter_map(|run| run.beside(point))
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, byte, end)| (byte, end))
            })?;
        let index = match self.stops.binary_search_by_key(&byte, |s| s.byte) {
            Ok(i) => i,
            Err(i) if end => i,
            Err(i) => i - 1,
        };
        Some((index, end))
    }

    /// Page-local input in the same units and transform used by project().
    pub fn hit_projected(&self, matrix: [f64; 6], point: [f64; 2]) -> Option<usize> {
        self.hit(geometry::inverse(matrix, point))
    }

    /// The quads that mark a search match. Unlike a selection, a match may begin or end inside a
    /// glyph that stands for several letters ("fi" in "office"): the mark covers the whole glyph.
    pub fn mark_quads(&self, start: usize, end: usize) -> Option<Vec<[f64; 8]>> {
        self.match_quads(start, end, false)
    }

    fn match_quads(&self, start: usize, end: usize, permanent: bool) -> Option<Vec<[f64; 8]>> {
        let byte = |offset| {
            let stop = self.stops.binary_search_by_key(&offset, |s| s.utf16).ok()?;
            Some(self.stops[stop].byte)
        };
        let bytes = byte(start)?..byte(end)?;
        let first = self
            .runs
            .partition_point(|run| run.bytes.end <= bytes.start);
        let mut quads = Vec::new();
        for run in &self.runs[first..] {
            if run.bytes.start >= bytes.end {
                break;
            }
            let whole = run.whole(&bytes);
            if permanent
                && whole != bytes
                && whole.start <= run.bytes.start
                && whole.end >= run.bytes.end
            {
                return None;
            }
            run.append_quads(&whole, &mut quads).ok()?;
        }
        Some(quads)
    }

    /// Exact half-open UTF-16 boundaries only, in either drag direction.
    pub fn select(&self, anchor: usize, focus: usize) -> Result<Selection<'_>, String> {
        #[cfg(test)]
        SELECTS.set(SELECTS.get() + 1);
        let utf16 = anchor.min(focus)..anchor.max(focus);
        let byte = |offset| {
            self.stops
                .binary_search_by_key(&offset, |s| s.utf16)
                .map(|i| self.stops[i].byte)
                .map_err(|_| format!("UTF-16 offset {offset} is not a page grapheme boundary"))
        };
        let asked = byte(utf16.start)?..byte(utf16.end)?;
        let bytes = self.whole_zones(asked.clone());
        let utf16 = if bytes == asked {
            utf16
        } else {
            let at = |byte| self.utf16_at_byte(byte).ok_or("A zone without a boundary");
            at(bytes.start)?..at(bytes.end)?
        };
        let mut quads = Vec::new();
        if !bytes.is_empty() {
            let first = self
                .runs
                .partition_point(|run| run.bytes.end <= bytes.start);
            for run in &self.runs[first..] {
                if run.bytes.start >= bytes.end {
                    break;
                }
                run.append_quads(&bytes, &mut quads)?;
            }
        }
        Ok(Selection {
            text: &self.text[bytes.clone()],
            bytes,
            utf16,
            quads,
            page_match_index: None,
        })
    }

    pub fn occurrence(&self, hit: &Occurrence) -> Result<Selection<'_>, String> {
        let mut selected = self.select(hit.start_offset, hit.end_offset)?;
        selected.page_match_index = Some(hit.page_match_index);
        Ok(selected)
    }

    /// Maps a Text Review paragraph's `source` (with `preceding` paragraph sources before it)
    /// onto PDF-space quads in this page's text layer, matching Stable's `useReviewHighlight.ts`
    /// without mutating selection or search state.
    pub fn review_paragraph_quads(&self, preceding: &[&str], source: &str) -> Vec<[f64; 8]> {
        if let Some(bytes) = find_review_paragraph_bytes(&self.text, preceding, source)
            && let Some(floor) = self
                .stops
                .partition_point(|s| s.byte <= bytes.start)
                .checked_sub(1)
            && let Some(ceil_stop) = self
                .stops
                .get(self.stops.partition_point(|s| s.byte < bytes.end))
            && let Ok(selected) = self.select(self.stops[floor].utf16, ceil_stop.utf16)
            && !selected.quads.is_empty()
        {
            return selected.quads;
        }
        if let Some(search) = self.search.as_ref()
            && let Some(bytes) = find_review_paragraph_bytes(&search.text, preceding, source)
        {
            let start_u16 = search.text[..bytes.start].encode_utf16().count();
            let end_u16 = start_u16 + search.text[bytes].encode_utf16().count();
            if let Some((first, last)) = search.range(start_u16, end_u16)
                && let Some(from) = self.item_offset(first.entry as usize, first.start as usize)
                && let Some(to) = self.item_offset(last.entry as usize, last.end as usize)
                && let Some(floor) = self
                    .stops
                    .partition_point(|s| s.utf16 <= from)
                    .checked_sub(1)
                && let Some(ceil_stop) =
                    self.stops.get(self.stops.partition_point(|s| s.utf16 < to))
                && let Ok(selected) = self.select(self.stops[floor].utf16, ceil_stop.utf16)
            {
                return selected.quads;
            }
        }
        Vec::new()
    }
}

/// Every boundary between letters. Segment across item boundaries: a separately painted vowel can
/// still belong to the preceding base letter.
fn stops(text: &str) -> Vec<Stop> {
    let mut stops = vec![Stop { utf16: 0, byte: 0 }];
    let mut utf16 = 0;
    for (byte, grapheme) in text.grapheme_indices(true) {
        utf16 += grapheme.encode_utf16().count();
        stops.push(Stop {
            byte: byte + grapheme.len(),
            utf16,
        });
    }
    stops
}

fn is_review_highlight_ignored(c: char) -> bool {
    c.is_whitespace() || c.general_category() == GeneralCategory::Format
}

fn fold_review_char(c: char) -> Option<&'static str> {
    match c {
        '\u{fb00}' => Some("ff"),
        '\u{fb01}' => Some("fi"),
        '\u{fb02}' => Some("fl"),
        '\u{fb03}' => Some("ffi"),
        '\u{fb04}' => Some("ffl"),
        '\u{fb05}' | '\u{fb06}' => Some("st"),
        '\u{17f}' => Some("s"),
        '\u{2019}' => Some("'"),
        _ => None,
    }
}

fn clean_review_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_review_highlight_ignored(c) {
            continue;
        }
        if let Some(folded) = fold_review_char(c) {
            out.push_str(folded);
        } else {
            out.push(c);
        }
    }
    out
}

/// Finds `source` in `haystack` after stripping whitespace and Unicode format characters,
/// advancing past `preceding` paragraphs first and falling back to the first match
/// (matching Stable's `useReviewHighlight.ts`).
fn find_review_paragraph_bytes(
    haystack: &str,
    preceding: &[&str],
    source: &str,
) -> Option<Range<usize>> {
    let needle = clean_review_text(source);
    if needle.is_empty() {
        return None;
    }
    let mut cleaned = String::with_capacity(haystack.len());
    let mut map: Vec<(usize, usize, usize)> = Vec::new();
    for (orig_start, ch) in haystack.char_indices() {
        if is_review_highlight_ignored(ch) {
            continue;
        }
        let orig_end = orig_start + ch.len_utf8();
        if let Some(folded) = fold_review_char(ch) {
            for fch in folded.chars() {
                let cleaned_start = cleaned.len();
                cleaned.push(fch);
                map.push((cleaned_start, orig_start, orig_end));
            }
        } else {
            let cleaned_start = cleaned.len();
            cleaned.push(ch);
            map.push((cleaned_start, orig_start, orig_end));
        }
    }
    if cleaned.is_empty() {
        return None;
    }
    let mut from = 0;
    for &previous in preceding {
        let segment = clean_review_text(previous);
        if segment.is_empty() {
            continue;
        }
        if let Some(rel) = cleaned[from..].find(&segment) {
            from += rel + segment.len();
        }
    }
    let start_cleaned = cleaned[from..]
        .find(&needle)
        .map(|rel| from + rel)
        .or_else(|| cleaned.find(&needle))?;
    let end_cleaned = start_cleaned + needle.len();
    let first_idx = map
        .binary_search_by_key(&start_cleaned, |&(c, _, _)| c)
        .ok()?;
    let last_idx = if end_cleaned == cleaned.len() {
        map.len() - 1
    } else {
        map.binary_search_by_key(&end_cleaned, |&(c, _, _)| c)
            .ok()?
            .checked_sub(1)?
    };
    Some(map[first_idx].1..map[last_idx].2)
}
