use super::{End, Inventory, Layer, Mark, Page, State};
use gpui::{Bounds, Pixels, point, px};
use std::sync::{Arc, Weak};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Default)]
pub(super) struct Navigation {
    source: Weak<Inventory>,
    stops: Arc<[Caret]>,
    pub(super) limit: Option<&'static str>,
    pub(super) column: Option<f64>,
}

#[derive(Default)]
struct Caret {
    offset: usize,
    x: f64,
    y: f64,
    line: usize,
    rtl: bool,
    word_start: bool,
    word_end: bool,
}

impl Navigation {
    // Build once for the moving page. Key repeat never reshapes or scans its text.
    fn new(text: &Arc<Inventory>) -> Self {
        let mut positions = vec![None; text.stops.len()];
        let index = |byte| text.stops.binary_search_by_key(&byte, |s| s.byte).ok();
        for run in &text.runs {
            run.caret_edges(text.zones.is_some(), |bytes, [x, y, u, v]| {
                if let Some(i) = index(bytes.start) {
                    positions[i] = Some((x, y));
                }
                if let Some(i) = index(bytes.end) {
                    positions[i].get_or_insert((u, v));
                }
            });
        }
        let mut stops = Vec::new();
        let mut line = 0;
        let mut rtl = false;
        for (s, position) in text.stops.iter().zip(positions) {
            let Some((x, y)) = position else { continue };
            if stops.is_empty() || text.text[..s.byte].ends_with('\n') {
                line += 1;
                let row = text.text[s.byte..].split('\n').next().unwrap_or_default();
                rtl = unicode_bidi::ParagraphBidiInfo::new(row, None)
                    .paragraph_level
                    .is_rtl();
            }
            stops.push(Caret {
                offset: s.utf16,
                x,
                y,
                line,
                rtl,
                ..Default::default()
            });
        }
        for (start, word) in text.text.unicode_word_indices() {
            let end = start + word.len();
            let from = text.utf16_at_byte(start);
            let to = text.utf16_at_byte(end);
            let i = stops.partition_point(|s| Some(s.offset) <= from);
            let j = stops.partition_point(|s| Some(s.offset) < to);
            if i > 0 && j < stops.len() {
                stops[i - 1].word_start = true;
                stops[j].word_end = true;
            }
        }
        Self {
            source: Arc::downgrade(text),
            stops: stops.into(),
            column: None,
            limit: None,
        }
    }

    fn step(&mut self, i: usize, key: &str, word: bool) -> usize {
        let stops = &self.stops;
        let current = &stops[i];
        let column = self.column.take().unwrap_or(current.x);
        if matches!(key, "left" | "right") {
            let forward = (key == "right") != current.rtl;
            if forward {
                return (i + 1..stops.len())
                    .find(|&j| !word || stops[j].word_end)
                    .unwrap_or(stops.len() - 1);
            }
            return (0..i)
                .rev()
                .find(|&j| !word || stops[j].word_start)
                .unwrap_or(0);
        }
        let line = match key {
            "home" => return stops.partition_point(|s| s.line < current.line),
            "end" => return stops.partition_point(|s| s.line <= current.line) - 1,
            "up" => current.line - 1,
            _ => current.line + 1,
        };
        self.column = Some(column);
        let first = stops.partition_point(|s| s.line < line);
        let last = stops.partition_point(|s| s.line <= line);
        (first..last)
            .min_by(|&a, &b| {
                (stops[a].x - column)
                    .abs()
                    .total_cmp(&(stops[b].x - column).abs())
            })
            .unwrap_or(i)
    }
}

impl Caret {
    fn position(&self, page: &Page) -> gpui::Point<Pixels> {
        let [a, b, c, d, x, y] = page.placement.matrix;
        point(
            px((x + a * self.x + c * self.y) as f32),
            px((y + b * self.x + d * self.y) as f32),
        )
    }
}

impl Layer {
    pub fn page_limit(&self) -> Option<&'static str> {
        self.keyboard.limit
    }

    pub fn match_end(&self, mark: &Mark) -> Option<usize> {
        let text = self.resident(mark.page)?;
        if let Some(zones) = &text.zones {
            let i = zones.found.iter().rposition(|&(a, b)| {
                a < b && a < mark.hit.end_offset && b > mark.hit.start_offset
            })?;
            return text.utf16_at_byte(text.runs[i].bytes.end);
        }
        text.visual_hit_range(mark.visuals, mark.query, mark.results, mark.hit)
            .map(|(_, end)| end)
    }

    pub fn search_caret(&mut self, page: usize, offset: usize) {
        if self.range.is_none_or(|(a, b)| a == b) {
            let end = End { page, offset };
            self.set_focus(end, end);
        }
    }

    pub fn keyboard_select(
        &mut self,
        key: &str,
        word: bool,
        viewport: Bounds<Pixels>,
    ) -> Option<gpui::Point<Pixels>> {
        let range = self
            .range
            .filter(|(a, b)| a != b || self.pages.contains_key(&b.page));
        for (&number, page) in &self.pages {
            if range.is_some_and(|(_, focus)| focus.page != number) {
                continue;
            }
            let State::Ready(text) = &page.state else {
                continue;
            };
            if !self.keyboard.source.ptr_eq(&Arc::downgrade(text)) {
                self.keyboard = Navigation::new(text);
            }
            let stops = &self.keyboard.stops;
            let i = if let Some((_, focus)) = range {
                stops
                    .binary_search_by_key(&focus.offset, |s| s.offset)
                    .ok()?
            } else {
                let Some(i) = stops.iter().position(|s| {
                    let p = s.position(page);
                    viewport.contains(&p) && page.painted_contains(p)
                }) else {
                    continue;
                };
                i
            };
            let anchor = range.map_or(
                End {
                    page: number,
                    offset: stops[i].offset,
                },
                |(a, _)| a,
            );
            let next = self.keyboard.step(i, key, word);
            let target = &self.keyboard.stops[next];
            let position = target.position(page);
            let focus = End {
                page: number,
                offset: target.offset,
            };
            let column = self.keyboard.column;
            self.set_focus(anchor, focus);
            self.keyboard.column = column;
            if next == i && !matches!(key, "home" | "end") {
                self.keyboard.limit = Some(if key == "up" || (key != "down" && i == 0) {
                    "status.pageStart"
                } else {
                    "status.pageEnd"
                });
            }
            return Some(position);
        }
        None
    }
}
