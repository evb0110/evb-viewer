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
mod geometry;
pub(crate) mod layer;
#[cfg(test)]
mod tests;

use geometry::Run;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

/// Matches the selectable text layer. In particular, keep presentation
/// ligatures and omit annotation appearances from the underlying page text.
pub fn text_query(page: u32) -> Value {
    json!({
        "kind": "text", "pageNumber": page,
        "options": {
            "includeMarkedContent": true, "disableNormalization": true,
            "textBox": "view", "omitUnmappedText": true, "includeCharMetrics": true
        }
    })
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
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Item(Item),
    Marker {
        #[serde(rename = "type")]
        _kind: String,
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

pub struct Inventory {
    text: String,
    stops: Vec<Stop>,
    runs: Vec<Run>,
    incomplete: bool,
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
        let Data::Text { content } = serde_json::from_value(data).map_err(|e| e.to_string())?;
        let content = content.ok_or("The engine declined text extraction")?;
        let mut text = String::new();
        let mut runs = Vec::new();
        let fallback = Style::default();
        for (index, entry) in content.items.into_iter().enumerate() {
            let Entry::Item(item) = entry else { continue };
            let style = item
                .font_name
                .as_ref()
                .and_then(|name| content.styles.get(name))
                .unwrap_or(&fallback);
            if !item.str.is_empty() {
                runs.push(Run::new(index, text.len(), &item, style));
                text.push_str(&item.str);
            }
            if item.has_eol {
                text.push('\n');
            }
        }
        // Segment across item boundaries: a separately painted vowel can
        // still belong to the preceding base letter.
        let mut stops = vec![Stop { utf16: 0, byte: 0 }];
        let mut utf16 = 0;
        for (byte, grapheme) in text.grapheme_indices(true) {
            utf16 += grapheme.encode_utf16().count();
            stops.push(Stop {
                byte: byte + grapheme.len(),
                utf16,
            });
        }
        Ok(Self {
            text,
            stops,
            runs,
            incomplete: content.has_unmapped_text || content.has_unsupported_actual_text,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn incomplete(&self) -> bool {
        self.incomplete
    }

    /// Source item indices (including intervening marked content) and
    /// their logical UTF-8 ranges in page text, in engine order.
    pub fn items(&self) -> impl Iterator<Item = (usize, Range<usize>)> + '_ {
        self.runs.iter().map(|run| (run.index, run.bytes.clone()))
    }

    /// Resolve a PDF-space pointer to the nearer logical UTF-16 boundary.
    /// Outside all text bands the pointer cannot select a neighbouring column.
    pub fn hit(&self, point: [f64; 2]) -> Option<usize> {
        let (byte, end) = self.runs.iter().find_map(|run| run.hit(point))?;
        let index = match self.stops.binary_search_by_key(&byte, |s| s.byte) {
            Ok(i) => i,
            Err(i) if end => i,
            Err(i) => i - 1,
        };
        Some(self.stops[index].utf16)
    }

    /// Page-local input in the same units and transform used by project().
    pub fn hit_projected(&self, matrix: [f64; 6], point: [f64; 2]) -> Option<usize> {
        self.hit(geometry::inverse(matrix, point))
    }

    /// Exact half-open UTF-16 boundaries only, in either drag direction.
    pub fn select(&self, anchor: usize, focus: usize) -> Result<Selection<'_>, String> {
        let utf16 = anchor.min(focus)..anchor.max(focus);
        let byte = |offset| {
            self.stops
                .binary_search_by_key(&offset, |s| s.utf16)
                .map(|i| self.stops[i].byte)
                .map_err(|_| format!("UTF-16 offset {offset} is not a page grapheme boundary"))
        };
        let bytes = byte(utf16.start)?..byte(utf16.end)?;
        let mut quads = Vec::new();
        if !bytes.is_empty() {
            for run in &self.runs {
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
}
