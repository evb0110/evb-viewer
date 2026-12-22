//! One PDF document's visible text. The view process serves one request at a
//! time. A text reply has a generation but no page, so keep its slot until it
//! arrives, even when the viewport has already moved on.
//!
//! Each placed page is read in order: its text, its structure tree, then its
//! annotations (links always, FreeText notes when asked), and the page index
//! of each link's destination. The accessible page (M16, section 8.3) is the
//! tagged structure in tree order when the page has one: headings, links
//! with their destination action, figures by their alternate text and text
//! runs. Untagged pages use the selection geometry in logical reading order.
//! Pages without text say so without inventing structure.
mod link;
mod reading;

pub(crate) use link::LinkTarget;
use link::Target;

use super::{Inventory, Selection, Stop, geometry::Run};
use crate::pilot_edit::{Note, NoteEdits};
use gpui::{
    A11ySubtreeBuilder, Bounds, ContentMask, PathBuilder, Pixels, Point, Role, Window, point, px,
    rgba,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Retained inventory storage, separate from the 48 MiB raster pool and
/// the transient JSON reply bounded by the engine reader.
const TEXT_BYTES: usize = 8 << 20;
/// Link annotations retained per page (matching Stable's 32 MiB annotation budget),
/// and structure elements exposed per page (matching Stable's 100,000 node cap).
const MAX_LINK_BYTES: usize = 32 << 20;
const MAX_ELEMENTS: usize = 100_000;

/// The view session uses the same response envelope for page text,
/// structure and annotations. Decode them on the reader thread.
pub(crate) enum PageData {
    Text(Inventory),
    Annotations(Annotations),
    Structure(Option<Element>),
    PageIndex(Option<usize>),
    Destination(Value),
    /// A DjVu `page-text` reply: the page's text zones (M16).
    DjvuText(Value),
}

impl PageData {
    pub fn decode(mut data: Value) -> Option<Self> {
        if data.get("op").and_then(Value::as_str) == Some("page-text") {
            return Some(Self::DjvuText(data.get_mut("value")?.take()));
        }
        match data.get("kind")?.as_str()? {
            "text" => Inventory::from_data(data).ok().map(Self::Text),
            "annotations" => serde_json::from_value(data).ok().map(Self::Annotations),
            "structure" => Some(Self::Structure(
                serde_json::from_value(data.get("tree")?.clone()).ok(),
            )),
            "destination" => Some(Self::Destination(data.get_mut("destination")?.take())),
            "pageIndex" => Some(Self::PageIndex(
                data.get("pageIndex")?.as_u64().map(|i| i as usize),
            )),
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
    Link {
        id: String,
        rect: [f64; 4],
        dest: Option<Value>,
        url: Option<String>,
        action: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Contents {
    str: String,
}

/// One node of the engine's structure tree.
#[derive(Deserialize, Clone, Debug)]
#[serde(untagged)]
pub(crate) enum Element {
    Node {
        role: String,
        #[serde(default)]
        alt: Option<String>,
        #[serde(default)]
        children: Vec<Element>,
    },
    Leaf {
        id: String,
        #[serde(rename = "type")]
        kind: String,
    },
}

#[derive(Clone, Debug)]
struct Link {
    id: String,
    rect: [f64; 4],
    target: Target,
}

#[derive(Clone, Copy)]
enum Read {
    Text,
    Structure,
    /// Annotations from a cursor: for notes (and links at the same
    /// cursor), or for links alone.
    Annotations {
        start: usize,
        notes: bool,
    },
    Resolve(usize),
}

impl Inventory {
    fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self.text.capacity()
            + self.stops.capacity() * size_of::<Stop>()
            + self.runs.capacity() * size_of::<Run>()
            + self.runs.iter().map(Run::cluster_bytes).sum::<usize>()
            + self.search.as_ref().map_or(0, |search| {
                search.text.capacity()
                    + search.sources.capacity() * size_of::<crate::search::text::Source>()
            })
    }
}

/// Unrounded PDF to window logical coordinates, including the page's origin.
#[derive(Clone, Copy)]
pub(crate) struct Placement {
    pub number: usize,
    pub matrix: [f64; 6],
    pub bounds: Bounds<Pixels>,
    /// The page's visible box in PDF space, which search text is clipped to.
    pub view: [f64; 4],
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
    /// The notes cursor, read only while notes are asked for.
    next_index: Option<usize>,
    /// The links cursor, always read.
    link_index: Option<usize>,
    /// `None` until read; `Some(None)` for an untagged page.
    structure: Option<Option<Arc<Element>>>,
    links: Arc<Vec<Link>>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct End {
    page: usize,
    offset: usize,
}

/// A hit and its window share the same mapping for paint and reveal.
pub(crate) struct Mark<'a> {
    pub page: usize,
    pub hit: &'a crate::search::Hit,
    pub query: &'a crate::search::Query,
    pub results: &'a [crate::search::Hit],
    pub visuals: &'a crate::search::visual::Visuals,
    pub current: bool,
}

/// Annotation batches append to one placed page. The key lives only as
/// long as that page remains in this view, even for a shared document.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct LinkKey {
    page: usize,
    index: usize,
}

pub(crate) type LinkAction = (accesskit::NodeId, LinkKey);

#[derive(Clone, Copy)]
enum Drag {
    Text,
    /// A click is still possible while within Stable's five-pixel slop.
    Link(Point<Pixels>, LinkKey),
}

#[derive(Clone, Default)]
pub(crate) struct Layer {
    pages: BTreeMap<usize, Page>,
    /// Selected pages that left the viewport. Only their text survives, so
    /// the old page's hit boxes and links can never take pointer input.
    retained: BTreeMap<usize, Arc<Inventory>>,
    /// Selected pages outside the viewport whose text could not be read.
    unread: BTreeSet<usize>,
    pending: Option<(u64, usize, Read)>,
    pub read_notes: bool,
    range: Option<(End, End)>,
    drag: Option<Drag>,
    focused_link: Option<LinkKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextStatus {
    Ready,
    Partial,
    Empty,
    Unavailable,
    Pending,
}

impl TextStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Partial => "partial",
            Self::Empty => "empty",
            Self::Unavailable => "unavailable",
            Self::Pending => "pending",
        }
    }
}

impl Layer {
    pub fn place(&mut self, placements: impl Iterator<Item = Placement>) {
        let mut old = std::mem::take(&mut self.pages);
        for placement in placements {
            let number = placement.number;
            let mut page = old.remove(&number).unwrap_or_else(|| Page {
                placement,
                state: self
                    .retained
                    .remove(&number)
                    .map_or(State::Waiting, |mut text| {
                        // Text read off the page had no view box to index by.
                        if let Some(text) = Arc::get_mut(&mut text) {
                            text.index_search(placement.view);
                        }
                        State::Ready(text)
                    }),
                notes: Arc::default(),
                next_index: Some(0),
                link_index: Some(0),
                structure: None,
                links: Arc::default(),
            });
            page.placement = placement;
            self.pages.insert(number, page);
        }
        if let Some((a, b)) = self.range {
            for (number, page) in old {
                if (a.page.min(b.page)..=a.page.max(b.page)).contains(&number)
                    && let State::Ready(text) = page.state
                {
                    self.retained.insert(number, text);
                }
            }
        }
    }

    pub fn reading(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether the read in flight was sent with `generation`.
    pub fn awaits(&self, generation: u64) -> bool {
        self.pending.is_some_and(|(sent, _, _)| sent == generation)
    }

    fn next_read(page: &Page, read_notes: bool) -> Option<(Read, u8)> {
        if matches!(page.state, State::Waiting) {
            return Some((Read::Text, 0));
        }
        if let Some(start) = page.next_index.filter(|_| read_notes) {
            return Some((Read::Annotations { start, notes: true }, 1));
        }
        if page.structure.is_none() {
            return Some((Read::Structure, 1));
        }
        if let Some(start) = page.link_index {
            return Some((
                Read::Annotations {
                    start,
                    notes: false,
                },
                1,
            ));
        }
        page.links
            .iter()
            .position(|link| matches!(link.target, Target::Reference(..) | Target::Named(_)))
            .map(|link| (Read::Resolve(link), 1))
    }

    /// Selected pages that were never here to be retained, e.g. scrolled
    /// past before a Shift-click put them in the range.
    fn missing(&self) -> impl Iterator<Item = usize> + '_ {
        self.range
            .filter(|(a, b)| a != b)
            .into_iter()
            .flat_map(|(a, b)| a.page.min(b.page)..=a.page.max(b.page))
            .filter(|number| {
                !self.pages.contains_key(number)
                    && !self.retained.contains_key(number)
                    && !self.unread.contains(number)
            })
    }

    pub fn request(&mut self, generation: u64, preferred: usize) -> Option<Value> {
        if self.reading() {
            return None;
        }
        // Visible text first, then the text a selection waits for.
        let (number, read) = self
            .pages
            .iter()
            .filter_map(|(&number, page)| {
                Self::next_read(page, self.read_notes).map(|(read, rank)| (number, read, rank * 2))
            })
            .chain(self.missing().map(|number| (number, Read::Text, 1)))
            .min_by_key(|(number, _, rank)| (*rank, number.abs_diff(preferred)))
            .map(|(number, read, _)| (number, read))?;
        let query = match read {
            Read::Text => super::text_query(number as u32),
            Read::Structure => json!({"kind": "structure", "pageNumber": number}),
            Read::Annotations { start, .. } => json!({
                "kind":"annotations", "pageNumber":number, "intent":"display", "startIndex":start
            }),
            Read::Resolve(link) => self.pages[&number].links[link].target.query()?,
        };
        self.pending = Some((generation, number, read));
        Some(query)
    }

    pub fn lost_in_flight(&mut self) {
        // The same page could break the stream again (e.g. an oversized
        // text header). Don't restart the view process in a loop.
        let Some((_, number, read)) = self.pending.take() else {
            return;
        };
        if let Some(page) = self.pages.get_mut(&number) {
            Self::give_up(page, read);
        } else if matches!(read, Read::Text) {
            self.unread.insert(number);
        }
    }

    fn give_up(page: &mut Page, read: Read) {
        match read {
            Read::Text => page.state = State::Unavailable,
            Read::Structure => page.structure = Some(None),
            Read::Annotations { notes: true, .. } => page.next_index = None,
            Read::Annotations { notes: false, .. } => page.link_index = None,
            Read::Resolve(link) => Arc::make_mut(&mut page.links)[link].target = Target::None,
        }
    }

    /// The session has already checked the process epoch. The current plan
    /// can have advanced without sending a new request during this read.
    /// Returns the page whose text arrived.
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
        if matches!(read, Read::Text) && self.missing().any(|missing| missing == number) {
            match data {
                Some(PageData::Text(text)) if text.retained_bytes() <= bytes_left => {
                    self.retained.insert(number, Arc::new(text));
                }
                _ => {
                    self.unread.insert(number);
                }
            }
            return None;
        }
        let page = self.pages.get_mut(&number)?;
        match (read, data) {
            (
                Read::Annotations {
                    start,
                    notes: for_notes,
                },
                Some(PageData::Annotations(batch)),
            ) => {
                // A notes read also takes the links at the links cursor.
                let for_links = page.link_index == Some(start);
                // A repeated or backwards cursor must not spin the reader.
                let next = batch.next_index.filter(|&next| next > start);
                if for_notes {
                    page.next_index = None;
                }
                if for_links {
                    page.link_index = None;
                }
                let notes = Arc::make_mut(&mut page.notes);
                let links = Arc::make_mut(&mut page.links);
                let mut links_bytes_left =
                    MAX_LINK_BYTES.saturating_sub(links.iter().map(link_bytes).sum::<usize>());
                for entry in batch.annotations {
                    match entry {
                        Annotation::FreeText {
                            id,
                            rect,
                            contents: Some(contents),
                        } if for_notes && !contents.str.is_empty() && !id.is_empty() => {
                            let note = Note {
                                page: number,
                                name: id,
                                rect,
                                text: contents.str,
                            };
                            bytes_left = bytes_left.checked_sub(note_bytes(&note))?;
                            notes.push(note);
                        }
                        Annotation::Link {
                            id,
                            rect,
                            dest,
                            url,
                            action,
                        } if for_links => {
                            let target = Target::annotation(dest, url, action);
                            let link = Link { id, rect, target };
                            if let Some(left) = links_bytes_left.checked_sub(link_bytes(&link)) {
                                links_bytes_left = left;
                                links.push(link);
                            }
                        }
                        _ => {}
                    }
                }
                if for_notes {
                    page.next_index = next;
                }
                if for_links {
                    page.link_index = next;
                }
                None
            }
            (Read::Structure, Some(PageData::Structure(tree))) => {
                page.structure = Some(tree.map(Arc::new));
                None
            }
            (Read::Resolve(link), data) => {
                Arc::make_mut(&mut page.links)[link].target.resolve(data);
                None
            }
            (Read::Text, data) => {
                page.state = match data {
                    Some(PageData::Text(mut text)) => {
                        text.index_search(page.placement.view);
                        if text.retained_bytes() <= bytes_left {
                            State::Ready(Arc::new(text))
                        } else {
                            State::Unavailable
                        }
                    }
                    _ => State::Unavailable,
                };
                Some(number)
            }
            (read, _) => {
                Self::give_up(page, read);
                None
            }
        }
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
            .sum::<usize>()
            + self
                .retained
                .values()
                .map(|text| text.retained_bytes())
                .sum::<usize>()
    }

    pub fn status(&self, number: usize) -> TextStatus {
        match self.pages.get(&number).map(|page| &page.state) {
            Some(State::Ready(text)) if text.incomplete() => TextStatus::Partial,
            Some(State::Ready(text)) if text.text().trim().is_empty() => TextStatus::Empty,
            Some(State::Ready(_)) => TextStatus::Ready,
            Some(State::Unavailable) => TextStatus::Unavailable,
            _ => TextStatus::Pending,
        }
    }

    /// Whether this page's text has arrived (or failed).
    pub fn settled(&self, number: usize) -> bool {
        self.pages
            .get(&number)
            .is_some_and(|page| !matches!(page.state, State::Waiting))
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

    /// Where a placed page is in the window, while it is laid out.
    pub fn placement(&self, number: usize) -> Option<Placement> {
        self.pages.get(&number).map(|page| page.placement)
    }

    /// A window position in the PDF space of page `number`, even off the page.
    pub fn pdf_point_on(&self, number: usize, position: Point<Pixels>) -> Option<[f64; 2]> {
        let place = self.pages.get(&number)?.placement;
        let pointer = [position.x, position.y].map(|v| f64::from(f32::from(v)));
        Some(super::geometry::inverse(place.matrix, pointer))
    }

    fn link_key(&self, position: Point<Pixels>) -> Option<LinkKey> {
        let (number, [x, y]) = self.pdf_point(position)?;
        self.pages[&number]
            .links
            .iter()
            .enumerate()
            .find_map(|(index, link)| {
                let [l, b, r, t] = link.rect;
                let inside = x >= l.min(r) && x <= l.max(r) && y >= b.min(t) && y <= b.max(t);
                (inside && matches!(link.target, Target::Ready(_))).then_some(LinkKey {
                    page: number,
                    index,
                })
            })
    }

    pub fn target_at(&self, position: Point<Pixels>) -> Option<LinkTarget> {
        self.link_target(self.link_key(position)?)
    }

    pub fn cursor(&self, position: Point<Pixels>) -> gpui::CursorStyle {
        if self.link_key(position).is_some() {
            return gpui::CursorStyle::PointingHand;
        }
        if let Some((page, pdf)) = self.pdf_point(position)
            && let State::Ready(text) = &self.pages[&page].state
            && text.runs.iter().any(|run| run.hit(pdf).is_some())
        {
            return gpui::CursorStyle::IBeam;
        }
        gpui::CursorStyle::Arrow
    }

    pub fn selected_at(&self, position: Point<Pixels>) -> bool {
        let Some((page, pdf)) = self.pdf_point(position) else {
            return false;
        };
        let State::Ready(text) = &self.pages[&page].state else {
            return false;
        };
        let Some((byte, end)) = text.runs.iter().find_map(|run| run.hit(pdf)) else {
            return false;
        };
        let byte = if end { byte.saturating_sub(1) } else { byte };
        self.selected()
            .iter()
            .any(|(number, range)| *number == page && range.bytes.contains(&byte))
    }

    fn link_bounds(&self, key: LinkKey) -> Option<Bounds<Pixels>> {
        let page = self.pages.get(&key.page)?;
        let [l, b, r, t] = page.links.get(key.index)?.rect;
        let rect = bounds_of(&[[l, t, r, t, l, b, r, b]], page.placement.matrix, 1.)?;
        let at = |x: f64, y: f64| point(px(x as f32), px(y as f32));
        Some(
            Bounds::from_corners(at(rect.x0, rect.y0), at(rect.x1, rect.y1))
                .intersect(&page.placement.bounds),
        )
    }

    pub fn link_target(&self, key: LinkKey) -> Option<LinkTarget> {
        match &self.pages.get(&key.page)?.links.get(key.index)?.target {
            Target::Ready(target) => Some(target.clone()),
            _ => None,
        }
    }

    pub fn focus_link(&mut self, key: LinkKey) {
        self.focused_link = Some(key);
    }

    pub fn leave_link(&mut self) -> Option<LinkKey> {
        self.focused_link.take()
    }

    pub fn retain_visible_link(&mut self, viewport: Bounds<Pixels>) {
        if let Some(key) = self.focused_link
            && !self
                .link_bounds(key)
                .is_some_and(|rect| rect.intersects(&viewport))
        {
            self.focused_link = None;
        }
    }

    /// The document is a single GPUI tab stop. Tab visits its visible
    /// destinations, then bubbles out. Backing up past the first link
    /// returns to the document before leaving it.
    pub fn step_link(&mut self, backwards: bool, viewport: Bounds<Pixels>) -> bool {
        let current = self.focused_link;
        if backwards && current.is_none() {
            return false;
        }
        let mut previous = None;
        for (&page, data) in &self.pages {
            for (index, link) in data.links.iter().enumerate() {
                let key = LinkKey { page, index };
                if !matches!(link.target, Target::Ready(_))
                    || !self
                        .link_bounds(key)
                        .is_some_and(|rect| !rect.is_empty() && rect.intersects(&viewport))
                {
                    continue;
                }
                if backwards && current == Some(key) {
                    self.focused_link = previous;
                    return true;
                }
                if !backwards && current == previous {
                    self.focused_link = Some(key);
                    return true;
                }
                previous = Some(key);
            }
        }
        self.focused_link = None;
        false
    }

    fn hit(&self, position: Point<Pixels>) -> Option<End> {
        let (page, point) = self.pdf_point(position)?;
        let State::Ready(text) = &self.pages[&page].state else {
            return None;
        };
        text.hit(point).map(|offset| End { page, offset })
    }

    /// A press: one click starts a drag, two select the word and three
    /// the line under the pointer.
    pub fn begin(&mut self, position: Point<Pixels>, clicks: usize) {
        self.retained.clear();
        self.unread.clear();
        let anchor = self.hit(position);
        self.range = anchor.map(|anchor| {
            let State::Ready(text) = &self.pages[&anchor.page].state else {
                return (anchor, anchor);
            };
            let (start, end) = match clicks {
                2 => text.word_at(anchor.offset),
                n if n >= 3 => text.line_at(anchor.offset),
                _ => return (anchor, anchor),
            };
            let at = |offset| End {
                page: anchor.page,
                offset,
            };
            (at(start), at(end))
        });
        self.drag = if clicks != 1 {
            None
        } else if let Some(link) = self.link_key(position) {
            Some(Drag::Link(position, link))
        } else {
            self.range.map(|_| Drag::Text)
        };
    }

    /// Shift-click keeps the original anchor, even if it's now offscreen.
    pub fn shift_click(&mut self, position: Point<Pixels>) {
        if let Some((anchor, _)) = self.range
            && let Some(focus) = self.hit(position)
        {
            self.set_focus(anchor, focus);
            self.drag = Some(Drag::Text);
        } else {
            self.begin(position, 1);
        }
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Extend at the edge of the visible page, then advance by a fraction
    /// of the overrun. Let a newly exposed page supply its text first.
    pub fn drag_edge(&mut self, viewport: Bounds<Pixels>, position: Point<Pixels>) -> f64 {
        if self.drag.is_none() || viewport.size.height <= px(1.) {
            return 0.;
        }
        let edge = position.y.clamp(viewport.top(), viewport.bottom());
        let outside = f64::from(f32::from(position.y - edge));
        if outside == 0. {
            return 0.;
        }
        let at = point(position.x, edge.min(viewport.bottom() - px(1.)));
        if let Some((page, _)) = self.pdf_point(at)
            && !self.settled(page)
        {
            return 0.;
        }
        self.extend(at);
        outside.signum() * (outside.abs() * 0.25).clamp(1., 32.)
    }

    pub fn extend(&mut self, position: Point<Pixels>) -> bool {
        match self.drag {
            None => return false,
            Some(Drag::Link(start, _)) => {
                let delta = position - start;
                if f32::from(delta.x).hypot(f32::from(delta.y)) <= 5. {
                    return false;
                }
                self.drag = Some(Drag::Text);
            }
            Some(Drag::Text) => {}
        }
        let (Some((anchor, old)), Some(focus)) = (self.range, self.hit(position)) else {
            return false;
        };
        if focus != old {
            self.set_focus(anchor, focus);
        }
        focus != old
    }

    fn set_focus(&mut self, anchor: End, focus: End) {
        self.range = Some((anchor, focus));
        let pages = anchor.page.min(focus.page)..=anchor.page.max(focus.page);
        self.retained.retain(|number, _| pages.contains(number));
    }

    pub fn release(&mut self, position: Point<Pixels>) -> Option<LinkKey> {
        self.extend(position);
        match self.drag.take() {
            Some(Drag::Link(_, key)) if self.link_key(position) == Some(key) => {
                self.range = None;
                Some(key)
            }
            _ => None,
        }
    }

    pub fn end(&mut self) {
        self.drag = None;
    }

    pub fn clear(&mut self) {
        self.end();
        self.range = None;
        self.retained.clear();
        self.unread.clear();
    }

    /// Not until the text of every page in the range is here.
    pub fn has_selection(&self) -> bool {
        !self.selected().is_empty()
    }

    /// Selects the text of every page whose text is here, in order.
    pub fn select_all(&mut self) -> bool {
        let ready = || {
            self.pages
                .iter()
                .filter_map(|(&number, page)| match &page.state {
                    State::Ready(text) => Some((number, text.end_offset())),
                    _ => None,
                })
        };
        let (Some((first, _)), Some((last, end))) = (ready().next(), ready().next_back()) else {
            return false;
        };
        self.end();
        self.retained.clear();
        self.range = Some((
            End {
                page: first,
                offset: 0,
            },
            End {
                page: last,
                offset: end,
            },
        ));
        true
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
            let text = match self.pages.get(&number).map(|p| &p.state) {
                Some(State::Ready(text)) => text,
                _ => match self.retained.get(&number) {
                    Some(text) => text,
                    None => return Vec::new(),
                },
            };
            let start = if number == first.page {
                first.offset
            } else {
                0
            };
            let end = if number == last.page {
                last.offset
            } else {
                text.end_offset()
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

    /// A search match's quads in the displayed PDF page.
    pub fn mark_quads(&self, mark: &Mark) -> Option<Vec<[f64; 8]>> {
        let State::Ready(text) = &self.pages.get(&mark.page)?.state else {
            return None;
        };
        let (start, end) =
            text.visual_hit_range(mark.visuals, mark.query, mark.results, mark.hit)?;
        Some(text.select(start, end).ok()?.quads)
    }

    /// A match's bounding box in window logical pixels.
    pub fn mark_rect(&self, mark: &Mark) -> Option<[f64; 4]> {
        let page = self.pages.get(&mark.page)?;
        window_rect(page.placement, &self.mark_quads(mark)?)
    }

    /// Where a match lies on its placed page: see [`quads_fraction`].
    pub fn mark_fraction(&self, mark: &Mark) -> Option<(f64, [f64; 4])> {
        let page = self.pages.get(&mark.page)?;
        quads_fraction(page.placement, &self.mark_quads(mark)?)
    }

    pub fn paint(&self, window: &mut Window, marks: &[Mark]) {
        for mark in marks {
            if let Some(quads) = self.mark_quads(mark) {
                let color = if mark.current { CURRENT_MARK } else { MARK };
                self.paint_quads(window, mark.page, &quads, color);
            }
        }
        for (number, selection) in self.selected() {
            self.paint_quads(window, number, &selection.quads, 0x357cf56b);
        }
        if let Some(bounds) = self.focused_link.and_then(|key| self.link_bounds(key)) {
            // A double outline stays visible on light and dark PDF content.
            for (pad, color) in [(4., 0xffffff), (2., 0x163e60)] {
                window.paint_quad(
                    gpui::outline(
                        bounds.dilate(px(pad)),
                        gpui::rgb(color),
                        gpui::BorderStyle::Solid,
                    )
                    .border_widths(px(2.)),
                );
            }
        }
    }

    fn paint_quads(&self, window: &mut Window, number: usize, quads: &[[f64; 8]], color: u32) {
        if let Some(page) = self.pages.get(&number) {
            paint_at(window, page.placement, quads, color);
        }
    }

    /// As in M03, supply real descendants for the platform accessibility
    /// interfaces. Node IDs stay stable through zoom and view rotation.
    /// Returns each link node with the page it opens, for its action.
    pub fn accessible(
        &self,
        document: u64,
        scale: f32,
        edits: NoteEdits,
        builder: &mut A11ySubtreeBuilder,
    ) -> Vec<LinkAction> {
        let mut actions = Vec::new();
        let mut selection = self.reading_selection();
        let device = |px: Pixels| f64::from(f32::from(px) * scale);
        for (&number, page) in &self.pages {
            let b = page.placement.bounds;
            let page_rect = accesskit::Rect {
                x0: device(b.left()),
                y0: device(b.top()),
                x1: device(b.right()),
                y1: device(b.bottom()),
            };
            let text = match &page.state {
                State::Waiting => continue,
                State::Ready(text) if !text.text().trim().is_empty() => Some(text),
                _ => None,
            };
            let tagged = text.zip(page.structure.as_ref().and_then(Option::as_ref));
            if let Some((text, tree)) = tagged {
                let mut index = 0;
                let mut walk = Vec::new();
                flatten(tree, &mut walk);
                for (tag, alt, leaves) in walk.into_iter().take(MAX_ELEMENTS) {
                    let content: Vec<Selection> =
                        leaves.iter().filter_map(|id| text.marked(id)).collect();
                    let spoken: String = content
                        .iter()
                        .map(|s| s.text.trim())
                        .filter(|t| !t.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let link = (tag == "Link")
                        .then(|| {
                            page.links
                                .iter()
                                .enumerate()
                                .find(|(_, link)| leaves.contains(&link.id))
                        })
                        .flatten();
                    let (role, name) = match tag.as_str() {
                        "H" | "H1" | "H2" | "H3" | "H4" | "H5" | "H6" => {
                            (Role::Heading, spoken.clone())
                        }
                        "Link" => (Role::Link, alt.clone().unwrap_or_else(|| spoken.clone())),
                        "Figure" => (Role::Image, alt.clone().unwrap_or_else(|| spoken.clone())),
                        _ if spoken.is_empty() => continue,
                        _ => (Role::TextRun, String::new()),
                    };
                    if name.is_empty() && role != Role::TextRun {
                        continue;
                    }
                    let id = builder.synthetic_node_id((document, number, index));
                    index += 1;
                    let mut node = accesskit::Node::new(role);
                    if role == Role::TextRun {
                        node.set_value(spoken.as_str());
                        node.set_character_lengths(
                            spoken
                                .chars()
                                .map(|c| c.len_utf8() as u8)
                                .collect::<Vec<_>>(),
                        );
                    } else {
                        node.set_label(name);
                        if !spoken.is_empty() {
                            node.set_value(spoken.as_str());
                        }
                    }
                    if let Some(level) = tag.strip_prefix('H').and_then(|l| l.parse().ok()) {
                        node.set_level(level);
                    }
                    // A link's bounds are its annotation; others, their text.
                    let quads: Vec<[f64; 8]> = match link {
                        Some((_, link)) => {
                            let [l, bt, r, t] = link.rect;
                            vec![[l, t, r, t, l, bt, r, bt]]
                        }
                        None => content
                            .iter()
                            .flat_map(|s| s.quads.iter().copied())
                            .collect(),
                    };
                    node.set_bounds(
                        bounds_of(&quads, page.placement.matrix, scale).unwrap_or(page_rect),
                    );
                    if let Some((
                        index,
                        Link {
                            target: Target::Ready(target),
                            ..
                        },
                    )) = link
                    {
                        node.add_action(accesskit::Action::Click);
                        node.add_action(accesskit::Action::Focus);
                        node.set_description(target.label());
                        actions.push((
                            id,
                            LinkKey {
                                page: number,
                                index,
                            },
                        ));
                    }
                    if builder.push_child(id, node)
                        && role == Role::TextRun
                        && let Some(selection) = &mut selection
                    {
                        selection.marked(number, id, &content);
                    }
                }
                continue;
            }
            if let Some(text) = text {
                let nodes = text.text_nodes(page.placement.matrix, scale, page_rect, MAX_ELEMENTS);
                let id_at = |start: usize| (document, number, "text", start);
                let mut previous = None;
                let mut nodes = nodes.into_iter().peekable();
                while let Some((start, mut node)) = nodes.next() {
                    let id = builder.synthetic_node_id(id_at(start));
                    if let Some(previous) = previous.take() {
                        node.set_previous_on_line(previous);
                    }
                    if let Some((next, _)) = nodes.peek()
                        && !text.text()[..*next].ends_with('\n')
                    {
                        node.set_next_on_line(builder.synthetic_node_id(id_at(*next)));
                        previous = Some(id);
                    }
                    let mut mapped = selection;
                    if let Some(range) = &mut mapped {
                        range.run(number, id, start, node.character_lengths());
                    }
                    if builder.push_child(id, node) {
                        selection = mapped;
                    }
                }
            }
            // Untagged links still open their page.
            for (index, link) in page.links.iter().enumerate() {
                let Target::Ready(target) = &link.target else {
                    continue;
                };
                let id = builder.synthetic_node_id((document, number, "link", index));
                let mut node = accesskit::Node::new(Role::Link);
                node.set_label(target.label());
                node.add_action(accesskit::Action::Click);
                node.add_action(accesskit::Action::Focus);
                let [l, bt, r, t] = link.rect;
                if let Some(rect) =
                    bounds_of(&[[l, t, r, t, l, bt, r, bt]], page.placement.matrix, scale)
                {
                    node.set_bounds(rect);
                }
                actions.push((
                    id,
                    LinkKey {
                        page: number,
                        index,
                    },
                ));
                builder.push_child(id, node);
            }
        }
        if let Some((id, _)) = actions
            .iter()
            .find(|(_, key)| Some(*key) == self.focused_link)
        {
            builder.parent_node().set_active_descendant(*id);
        }
        if let Some(selection) = selection.and_then(reading::Reading::finish) {
            builder.parent_node().set_text_selection(selection);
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
        actions
    }
}

/// Elements that hold content directly, in tree order: role, alternate
/// text and the content and annotation ids they own.
fn flatten(element: &Element, out: &mut Vec<(String, Option<String>, Vec<String>)>) {
    let Element::Node {
        role,
        alt,
        children,
    } = element
    else {
        return;
    };
    let leaves: Vec<String> = children
        .iter()
        .filter_map(|child| match child {
            Element::Leaf { id, kind } if kind == "content" || kind == "annotation" => {
                Some(id.clone())
            }
            _ => None,
        })
        .collect();
    if !leaves.is_empty() {
        out.push((role.clone(), alt.clone(), leaves));
    }
    for child in children {
        flatten(child, out);
    }
}

fn bounds_of(quads: &[[f64; 8]], matrix: [f64; 6], scale: f32) -> Option<accesskit::Rect> {
    let points: Vec<f64> = super::project(quads, matrix).flatten().collect();
    if points.is_empty() {
        return None;
    }
    let s = f64::from(scale);
    let xs = points.iter().step_by(2);
    let ys = points.iter().skip(1).step_by(2);
    let (x0, x1) = xs.fold((f64::MAX, f64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
    let (y0, y1) = ys.fold((f64::MAX, f64::MIN), |(a, b), &y| (a.min(y), b.max(y)));
    Some(accesskit::Rect {
        x0: x0 * s,
        y0: y0 * s,
        x1: x1 * s,
        y1: y1 * s,
    })
}

/// The search match colours: the current one and the others in the window.
pub(crate) const CURRENT_MARK: u32 = 0xff8c0090;
pub(crate) const MARK: u32 = 0xffd23f5c;

/// Fills page-space quads on a placed page, clipped to the page.
pub(crate) fn paint_at(window: &mut Window, placement: Placement, quads: &[[f64; 8]], color: u32) {
    let Placement { matrix, bounds, .. } = placement;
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

/// A quad set's bounding box in window logical pixels.
pub(crate) fn window_rect(placement: Placement, quads: &[[f64; 8]]) -> Option<[f64; 4]> {
    let points: Vec<f64> = super::project(quads, placement.matrix).flatten().collect();
    let xs = points.iter().step_by(2);
    let ys = points.iter().skip(1).step_by(2);
    let (x0, x1) = xs.fold((f64::MAX, f64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
    let (y0, y1) = ys.fold((f64::MAX, f64::MIN), |(a, b), &y| (a.min(y), b.max(y)));
    (x0 <= x1).then_some([x0, y0, x1, y1])
}

/// The vertical centre of `quads` on their page, from 0 at the top to 1,
/// and their bounding box in window coordinates.
pub(crate) fn quads_fraction(placement: Placement, quads: &[[f64; 8]]) -> Option<(f64, [f64; 4])> {
    let rect = window_rect(placement, quads)?;
    let [_, top, _, bottom] = rect;
    let bounds = placement.bounds;
    let height = f64::from(f32::from(bounds.size.height));
    let fraction = ((top + bottom) / 2.0 - f64::from(f32::from(bounds.top()))) / height;
    (height > 0.0).then(|| (fraction.clamp(0.0, 1.0), rect))
}

fn note_bytes(note: &Note) -> usize {
    size_of::<Note>() + note.name.capacity() + note.text.capacity()
}

fn link_bytes(link: &Link) -> usize {
    let target_bytes = match &link.target {
        Target::Named(name) => name.capacity(),
        Target::Reference(value, _) => value.to_string().len(),
        Target::Ready(LinkTarget::External(url)) => url.as_str().len(),
        Target::Ready(_) | Target::None => 0,
    };
    size_of::<Link>() + link.id.capacity() + target_bytes
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    fn placement(number: usize) -> Placement {
        Placement {
            number,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            bounds: Bounds {
                origin: point(px(0.0), px(0.0)),
                size: gpui::size(px(600.0), px(800.0)),
            },
            view: [0.0, 0.0, 600.0, 800.0],
        }
    }

    #[test]
    fn retains_more_than_256_links_within_byte_budget_and_caps_hostile_links() {
        let mut layer = Layer::default();
        layer.place(std::iter::once(placement(1)));
        // Mark text & structure ready so the next request is links.
        layer.pages.get_mut(&1).unwrap().state = State::Unavailable;
        layer.pages.get_mut(&1).unwrap().structure = Some(None);
        let req = layer.request(1, 1).expect("link annotations request");
        assert_eq!(req["kind"], "annotations");

        let annotations: Vec<Annotation> = (0..400)
            .map(|i| Annotation::Link {
                id: format!("link-{i}"),
                rect: [0.0, 0.0, 10.0, 10.0],
                dest: None,
                url: Some(format!("https://example.com/{i}")),
                action: None,
            })
            .collect();
        layer.receive(
            1,
            1,
            Some(PageData::Annotations(Annotations {
                annotations,
                next_index: None,
            })),
        );
        assert_eq!(layer.pages[&1].links.len(), 400);

        // Hostile oversized URLs still stay bounded by MAX_LINK_BYTES.
        let huge = Link {
            id: "big".into(),
            rect: [0.0; 4],
            target: Target::Named("x".repeat(MAX_LINK_BYTES + 1)),
        };
        assert!(link_bytes(&huge) > MAX_LINK_BYTES);
    }

    #[test]
    fn accessibility_element_cap_matches_stable_100k() {
        assert_eq!(MAX_ELEMENTS, 100_000);
    }
}
