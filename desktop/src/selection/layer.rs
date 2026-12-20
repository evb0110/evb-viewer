//! One PDF document's visible text. The view process serves one request at a
//! time. A text reply has a generation but no page, so keep its slot until it
//! arrives, even when the viewport has already moved on.
use super::{Inventory, Selection, Stop, geometry::Run};
use crate::pilot_edit::{Note, NoteEdits};
use gpui::{
    A11ySubtreeBuilder, Bounds, ContentMask, PathBuilder, Pixels, Point, Role, Window, point, px,
    rgba,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

/// Retained inventory storage, separate from the 48 MiB raster pool and
/// the transient JSON reply bounded by the engine reader.
const TEXT_BYTES: usize = 8 << 20;

/// The view session uses the same response envelope for page text and
/// annotations. Decode both on the reader thread, before touching the UI.
pub(crate) enum PageData {
    Text(Inventory),
    Annotations(Annotations),
}

impl PageData {
    pub fn decode(data: Value) -> Option<Self> {
        match data.get("kind")?.as_str()? {
            "text" => Inventory::from_data(data).ok().map(Self::Text),
            "annotations" => serde_json::from_value(data).ok().map(Self::Annotations),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Annotations {
    annotations: Vec<Annotation>,
    next_index: Option<usize>,
}

#[derive(Deserialize)]
#[serde(tag = "subtype")]
enum Annotation {
    FreeText {
        id: String,
        rect: [f64; 4],
        #[serde(rename = "contentsObj")]
        contents: Option<Contents>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Contents {
    str: String,
}

#[derive(Clone, Copy)]
enum Read {
    Text,
    Annotations(usize),
}

impl Inventory {
    fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self.text.capacity()
            + self.stops.capacity() * size_of::<Stop>()
            + self.runs.capacity() * size_of::<Run>()
            + self.runs.iter().map(Run::cluster_bytes).sum::<usize>()
    }
}

/// Unrounded PDF to window logical coordinates, including the page's origin.
#[derive(Clone, Copy)]
pub(crate) struct Placement {
    pub number: usize,
    pub matrix: [f64; 6],
    pub bounds: Bounds<Pixels>,
}

#[derive(Clone)]
enum State {
    Waiting,
    Ready(Arc<Inventory>),
    Unavailable,
}

#[derive(Clone)]
struct Page {
    placement: Placement,
    state: State,
    notes: Arc<Vec<Note>>,
    next_index: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct End {
    page: usize,
    offset: usize,
}

#[derive(Clone, Default)]
pub(crate) struct Layer {
    pages: BTreeMap<usize, Page>,
    pending: Option<(u64, usize, Read)>,
    pub read_notes: bool,
    range: Option<(End, End)>,
    dragging: bool,
}

impl Layer {
    pub fn place(&mut self, placements: impl Iterator<Item = Placement>) {
        let mut old = std::mem::take(&mut self.pages);
        for placement in placements {
            let number = placement.number;
            let mut page = old.remove(&number).unwrap_or_else(|| Page {
                placement,
                state: State::Waiting,
                notes: Arc::default(),
                next_index: Some(0),
            });
            page.placement = placement;
            self.pages.insert(number, page);
        }
        if let Some((a, b)) = self.range
            && (old.contains_key(&a.page) || old.contains_key(&b.page))
        {
            self.clear();
        }
    }

    pub fn reading(&self) -> bool {
        self.pending.is_some()
    }

    pub fn request(&mut self, generation: u64, preferred: usize) -> Option<Value> {
        if self.reading() {
            return None;
        }
        let (&number, page) = self
            .pages
            .iter()
            .filter(|(_, page)| {
                matches!(page.state, State::Waiting)
                    || (self.read_notes && page.next_index.is_some())
            })
            .min_by_key(|(number, page)| {
                (
                    !matches!(page.state, State::Waiting),
                    number.abs_diff(preferred),
                )
            })?;
        let (read, query) = if matches!(page.state, State::Waiting) {
            (Read::Text, super::text_query(number as u32))
        } else {
            let index = page.next_index?;
            (
                Read::Annotations(index),
                json!({
                    "kind":"annotations", "pageNumber":number, "intent":"display", "startIndex":index
                }),
            )
        };
        self.pending = Some((generation, number, read));
        Some(query)
    }

    pub fn lost_in_flight(&mut self) {
        // The same page could break the stream again (e.g. an oversized
        // text header). Don't restart the view process in a loop.
        if let Some((_, number, read)) = self.pending.take()
            && let Some(page) = self.pages.get_mut(&number)
        {
            match read {
                Read::Text => page.state = State::Unavailable,
                Read::Annotations(_) => page.next_index = None,
            }
        }
    }

    /// The session has already checked the process epoch. The current plan
    /// can have advanced without sending a new request during this read.
    pub fn receive(
        &mut self,
        generation: u64,
        current: u64,
        data: Option<PageData>,
    ) -> Option<usize> {
        let (sent, number, read) = self.pending.take()?;
        if sent != generation || sent != current {
            return None;
        }
        let mut bytes_left = TEXT_BYTES - self.bytes();
        let page = self.pages.get_mut(&number)?;
        if let Read::Annotations(start) = read {
            page.next_index = None;
            let Some(PageData::Annotations(batch)) = data else {
                return None;
            };
            let notes = Arc::make_mut(&mut page.notes);
            for entry in batch.annotations {
                let Annotation::FreeText {
                    id,
                    rect,
                    contents: Some(contents),
                } = entry
                else {
                    continue;
                };
                if contents.str.is_empty() || id.is_empty() {
                    continue;
                }
                let note = Note {
                    page: number,
                    name: id,
                    rect,
                    text: contents.str,
                };
                bytes_left = bytes_left.checked_sub(note_bytes(&note))?;
                notes.push(note);
            }
            // A repeated or backwards cursor must not spin the reader.
            page.next_index = batch.next_index.filter(|&next| next > start);
            return None;
        }
        page.state = match data {
            Some(PageData::Text(text)) if text.retained_bytes() <= bytes_left => {
                State::Ready(Arc::new(text))
            }
            _ => State::Unavailable,
        };
        Some(number)
    }

    pub fn bytes(&self) -> usize {
        self.pages
            .values()
            .map(|page| {
                page.notes.iter().map(note_bytes).sum::<usize>()
                    + match &page.state {
                        State::Ready(text) => text.retained_bytes(),
                        _ => 0,
                    }
            })
            .sum()
    }

    pub fn status(&self, number: usize) -> &'static str {
        match self.pages.get(&number).map(|page| &page.state) {
            Some(State::Ready(text)) if text.incomplete() => "Partial text",
            Some(State::Ready(text)) if text.text().trim().is_empty() => "No selectable text",
            Some(State::Unavailable) => "Text unavailable",
            _ => "",
        }
    }

    /// Locate a pointer even on a scan. New notes and text selection use
    /// the same page origin, crop, scale, rotation and PDF coordinates.
    pub fn pdf_point(&self, position: Point<Pixels>) -> Option<(usize, [f64; 2])> {
        let place = self
            .pages
            .values()
            .map(|page| page.placement)
            .find(|place| place.bounds.contains(&position))?;
        let pointer = [position.x, position.y].map(|v| f64::from(f32::from(v)));
        Some((
            place.number,
            super::geometry::inverse(place.matrix, pointer),
        ))
    }

    fn hit(&self, position: Point<Pixels>) -> Option<End> {
        let (page, point) = self.pdf_point(position)?;
        let State::Ready(text) = &self.pages[&page].state else {
            return None;
        };
        text.hit(point).map(|offset| End { page, offset })
    }

    pub fn begin(&mut self, position: Point<Pixels>) {
        self.range = self.hit(position).map(|anchor| (anchor, anchor));
        self.dragging = self.range.is_some();
    }

    pub fn extend(&mut self, position: Point<Pixels>) -> bool {
        if self.dragging
            && let Some((anchor, old)) = self.range
            && let Some(focus) = self.hit(position)
            && focus != old
        {
            self.range = Some((anchor, focus));
            return true;
        }
        false
    }

    pub fn end(&mut self) {
        self.dragging = false;
    }

    pub fn clear(&mut self) {
        self.end();
        self.range = None;
    }

    /// The same ranges drive live paint, clipboard and future markup. Never
    /// return a partial copy across pages still waiting for their inventory.
    pub fn selected(&self) -> Vec<(usize, Selection<'_>)> {
        let Some((a, b)) = self.range.filter(|(a, b)| a != b) else {
            return Vec::new();
        };
        let (first, last) = (a.min(b), a.max(b));
        let mut result = Vec::new();
        for number in first.page..=last.page {
            let Some(State::Ready(text)) = self.pages.get(&number).map(|p| &p.state) else {
                return Vec::new();
            };
            let start = if number == first.page {
                first.offset
            } else {
                0
            };
            let end = if number == last.page {
                last.offset
            } else {
                text.stops.last().unwrap().utf16
            };
            let Ok(selected) = text.select(start, end) else {
                return Vec::new();
            };
            if !selected.text.is_empty() {
                result.push((number, selected));
            }
        }
        result
    }

    pub fn copy_text(&self) -> String {
        self.selected()
            .into_iter()
            .map(|(_, s)| s.text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn paint(&self, window: &mut Window, highlight: Option<(usize, &[[f64; 8]])>) {
        if let Some((number, quads)) = highlight {
            self.paint_quads(window, number, quads, 0xffdf4080);
        }
        for (number, selection) in self.selected() {
            self.paint_quads(window, number, &selection.quads, 0x357cf56b);
        }
    }

    fn paint_quads(&self, window: &mut Window, number: usize, quads: &[[f64; 8]], color: u32) {
        let Some(page) = self.pages.get(&number) else {
            return;
        };
        let Placement { matrix, bounds, .. } = page.placement;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for [x0, y0, x1, y1, x2, y2, x3, y3] in super::project(quads, matrix) {
                let p = |x: f64, y: f64| point(px(x as f32), px(y as f32));
                let mut path = PathBuilder::fill();
                path.move_to(p(x0, y0));
                path.line_to(p(x1, y1));
                path.line_to(p(x3, y3));
                path.line_to(p(x2, y2));
                path.close();
                if let Ok(path) = path.build() {
                    window.paint_path(path, rgba(color));
                }
            }
        });
    }

    /// As in M03, supply real TextRun descendants for the platform text
    /// interface. Node IDs stay stable through zoom and view rotation.
    pub fn accessible(
        &self,
        document: u64,
        scale: f32,
        edits: NoteEdits,
        builder: &mut A11ySubtreeBuilder,
    ) {
        for (&number, page) in &self.pages {
            let id = builder.synthetic_node_id((document, number));
            let mut node = match &page.state {
                State::Ready(text) if !text.text().trim().is_empty() => {
                    let mut node = accesskit::Node::new(Role::TextRun);
                    node.set_value(text.text());
                    // AccessKit lengths count bytes in a u8. Scalar lengths
                    // remain representable even for very long combining runs.
                    node.set_character_lengths(
                        text.text()
                            .chars()
                            .map(|c| c.len_utf8() as u8)
                            .collect::<Vec<_>>(),
                    );
                    node
                }
                State::Waiting => continue,
                _ => {
                    let mut node = accesskit::Node::new(Role::Label);
                    node.set_value(format!("Page {number}. {}", self.status(number)));
                    node
                }
            };
            let b = page.placement.bounds;
            let device = |px: Pixels| f64::from(f32::from(px) * scale);
            node.set_bounds(accesskit::Rect {
                x0: device(b.left()),
                y0: device(b.top()),
                x1: device(b.right()),
                y1: device(b.bottom()),
            });
            builder.push_child(id, node);
        }
        let saved = self
            .pages
            .values()
            .flat_map(|page| page.notes.iter())
            .filter(|note| {
                !edits
                    .removed
                    .iter()
                    .any(|(page, name)| *page == note.page && name == &note.name)
            });
        for note in saved.chain(edits.added.iter()) {
            let Some(page) = self.pages.get(&note.page) else {
                continue;
            };
            let id = builder.synthetic_node_id((document, "note", note.page, note.name.clone()));
            let mut node = accesskit::Node::new(Role::Note);
            node.set_label("FreeText note");
            // AT-SPI exposes a Note as a comment without the Text interface.
            // Its description is readable independently of the page text.
            node.set_description(note.text.clone());
            node.set_value(note.text.clone());
            let [l, b, r, t] = note.rect;
            let [a, c, d, e, x, y] = page.placement.matrix;
            // View transforms are quarter-turns. Opposite corners bound the note.
            let device = |u, v| {
                (
                    (a * u + d * v + x) * f64::from(scale),
                    (c * u + e * v + y) * f64::from(scale),
                )
            };
            let (x0, y0) = device(l, b);
            let (x1, y1) = device(r, t);
            node.set_bounds(accesskit::Rect {
                x0: x0.min(x1),
                y0: y0.min(y1),
                x1: x0.max(x1),
                y1: y0.max(y1),
            });
            builder.push_child(id, node);
        }
    }
}

fn note_bytes(note: &Note) -> usize {
    size_of::<Note>() + note.name.capacity() + note.text.capacity()
}
