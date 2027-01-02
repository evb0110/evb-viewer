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
pub(in crate::selection) mod structure;

pub(crate) use link::{Destination, LinkTarget, address as link_address};
use link::{Files, Target};
pub use reading::{PublishedRun, resolve_text_selection};

use super::{
    Inventory, Selection, Stop,
    copy::{CopyOutcome, CopyPage, CopyRequest},
    geometry::Run,
};
use crate::pilot_edit::{Note, NoteEdits};
use crate::shell::status::{self, Voice};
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

/// Retained visible and off-screen page text budget, separate from the 48 MiB
/// raster pool and the transient JSON reply bounded by the engine reader.
pub(in crate::selection) const TEXT_BYTES: usize = 32 << 20;
/// A single dense visible page is admitted up to 64 MiB after evicting
/// off-screen retained pages so dense pages remain selectable.
pub(in crate::selection) const MAX_SINGLE_PAGE_TEXT_BYTES: usize = 64 << 20;
/// Off-screen retained selection text budget; larger multi-page selections
/// read off-screen pages in bounded portions on Copy instead of holding every
/// page's full inventory in memory.
pub(in crate::selection) const RETAINED_TEXT_BYTES: usize = 16 << 20;
/// Independent budgets for FreeText notes and hyperlinks (matching Stable's
/// 32 MiB annotation budget; no 256-link count cap).
pub(in crate::selection) const NOTE_BYTES: usize = 32 << 20;
pub(in crate::selection) const LINK_BYTES: usize = 32 << 20;
/// Structure and accessibility elements exposed per page (matching Stable's
/// `MAX_STRUCT_TREE_NODES = 100_000`).
pub(in crate::selection) const MAX_ELEMENTS: usize = 100_000;

/// The longest selection that becomes a search query, in characters.
const MAX_PHRASE: usize = 100;

/// Selected words to search for, and where they start in the page's searchable
/// text, in the UTF-16 units of `Hit::start_offset`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Phrase {
    pub text: String,
    pub page: u32,
    pub at: usize,
}

/// Page text as the search index reads it, with line breaks as spaces.
fn one_line(text: &str) -> String {
    crate::search::text::joined(&crate::search::text::normalize(text))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// How a selection Copy should execute.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CopyPlan {
    Empty,
    Immediate(CopyOutcome),
    Portioned(CopyRequest),
}

/// The view session uses the same response envelope for page text,
/// structure and annotations. Decode them on the reader thread.
pub(crate) enum PageData {
    Text(Inventory),
    Annotations(Annotations),
    Structure(Option<Element>),
    PageIndex(Option<usize>),
    Destination(Value),
}

impl PageData {
    pub fn decode_for_page(data: Value, geometry: Option<([f64; 4], u16)>) -> Option<Self> {
        let mut reply = Self::decode(data)?;
        if let (Self::Text(text), Some((view, turn))) = (&mut reply, geometry) {
            text.index_search(view);
            text.place_zones(view, turn);
        }
        Some(reply)
    }

    pub fn decode(mut data: Value) -> Option<Self> {
        if data.get("op").and_then(Value::as_str) == Some("page-text") {
            return Inventory::from_data(data).ok().map(Self::Text);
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
    /// Also a paper clip: the list of attached files says what it opens.
    #[serde(alias = "FileAttachment")]
    Link {
        id: String,
        rect: [f64; 4],
        dest: Option<Value>,
        url: Option<String>,
        action: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Widget {
        rect: Option<[f64; 4]>,
        #[serde(default)]
        password: bool,
        field_type: Option<String>,
        #[serde(default)]
        read_only: bool,
        #[serde(default)]
        push_button: bool,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Contents {
    str: String,
}

/// One element node of the engine's structure tree (boxed inside [`Element`]
/// so `Leaf` entries in large tagged trees stay compact).
#[derive(Deserialize, Clone, Debug)]
pub(crate) struct StructNode {
    pub(super) role: String,
    #[serde(default)]
    pub(super) alt: Option<String>,
    #[serde(default, rename = "actualText")]
    pub(super) actual_text: Option<String>,
    #[serde(default)]
    pub(super) lang: Option<String>,
    #[serde(default, rename = "structId")]
    pub(super) struct_id: Option<String>,
    #[serde(default)]
    pub(super) scope: Option<String>,
    #[serde(default, rename = "rowSpan")]
    pub(super) row_span: Option<u32>,
    #[serde(default, rename = "colSpan")]
    pub(super) col_span: Option<u32>,
    #[serde(default)]
    pub(super) headers: Option<Vec<String>>,
    #[serde(default)]
    pub(super) summary: Option<String>,
    #[serde(default)]
    pub(super) short: Option<String>,
    #[serde(default)]
    pub(super) bbox: Option<[f64; 4]>,
    #[serde(default)]
    pub(super) children: Vec<Element>,
}

/// One node of the engine's structure tree.
#[derive(Deserialize, Clone, Debug)]
#[serde(untagged)]
pub(crate) enum Element {
    Node(Box<StructNode>),
    Leaf {
        id: String,
        #[serde(rename = "type")]
        kind: String,
    },
}

#[derive(Clone, Debug)]
pub(in crate::selection) struct Link {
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
            + self.zones.as_ref().map_or(0, |zones| {
                zones.text.capacity() * size_of::<u16>()
                    + zones.found.capacity() * size_of::<(usize, usize)>()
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

impl Placement {
    pub(crate) fn pdf_point(self, position: Point<Pixels>) -> [f64; 2] {
        let pointer = [position.x, position.y].map(|v| f64::from(f32::from(v)));
        super::geometry::inverse(self.matrix, pointer)
    }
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
    /// When `Some`, only these window-space bands of the page are painted
    /// (partially revealed sharp pages); `None` means all of `placement.bounds`.
    painted: Option<Vec<Bounds<Pixels>>>,
    state: State,
    notes: Arc<Vec<Note>>,
    /// The notes cursor, read only while notes are asked for.
    next_index: Option<usize>,
    /// The links cursor, always read.
    link_index: Option<usize>,
    /// `None` until read; `Some(None)` for an untagged page.
    structure: Option<Option<Arc<Element>>>,
    /// Precompiled nested accessibility plan when this page is tagged.
    tagged_plan: Option<Arc<structure::TaggedPlan>>,
    links: Arc<Vec<Link>>,
    /// Where the page shows form fields that a reader would fill in, read along with the links.
    fields: Arc<Vec<[f64; 4]>>,
}

impl Page {
    fn painted_slices(&self) -> &[Bounds<Pixels>] {
        self.painted
            .as_deref()
            .unwrap_or(std::slice::from_ref(&self.placement.bounds))
    }

    fn painted_contains(&self, position: Point<Pixels>) -> bool {
        self.painted_slices()
            .iter()
            .any(|bounds| bounds.contains(&position))
    }
}

fn bounds_to_accesskit(bounds: Bounds<Pixels>, scale: f32) -> accesskit::Rect {
    let device = |v: Pixels| f64::from(f32::from(v) * scale);
    accesskit::Rect {
        x0: device(bounds.left()),
        y0: device(bounds.top()),
        x1: device(bounds.right()),
        y1: device(bounds.bottom()),
    }
}

fn clipped_pdf_rect(
    page: &Page,
    rect: [f64; 4],
    scale: f32,
    require_center_painted: bool,
) -> Option<accesskit::Rect> {
    let projected = structure::project_pdf_rect(rect, page.placement.matrix, scale);
    let Some(bands) = &page.painted else {
        return Some(projected);
    };
    let inv = if scale > 0.0 { 1.0 / scale } else { 1.0 };
    let raw = Bounds::from_corners(
        point(px(projected.x0 as f32 * inv), px(projected.y0 as f32 * inv)),
        point(px(projected.x1 as f32 * inv), px(projected.y1 as f32 * inv)),
    );
    if require_center_painted && !page.painted_contains(raw.center()) {
        return None;
    }
    let visible = bands
        .iter()
        .map(|band| raw.intersect(band))
        .filter(|clipped| !clipped.is_empty())
        .reduce(|a, b| a.union(&b))?;
    Some(bounds_to_accesskit(visible, scale))
}

impl Page {
    /// Gives paper clips and links to attached files their target, and makes the names of the files
    /// in the text links, after the page's own, which win.
    fn link_files(&mut self, files: &Files) {
        for link in Arc::make_mut(&mut self.links) {
            if let Some(file) = files.links.get(&link.id) {
                link.target = Target::Ready(file.clone());
            }
        }
        let State::Ready(text) = &self.state else {
            return;
        };
        for (rect, file) in link::named_files(text, files) {
            let [l, b, r, t] = rect;
            let centre = [(l + r) / 2., (b + t) / 2.];
            let taken =
                |link: &Link| !matches!(link.target, Target::None) && contains(link.rect, centre);
            if !self.links.iter().any(taken) {
                Arc::make_mut(&mut self.links).push(Link {
                    id: String::new(),
                    rect,
                    target: Target::Ready(file),
                });
            }
        }
    }

    fn refresh_tagged_plan(&mut self, number: usize) {
        self.tagged_plan = match (
            &self.state,
            self.structure.as_ref().and_then(Option::as_ref),
        ) {
            (State::Ready(text), Some(tree)) => Some(structure::TaggedPlan::build(
                number,
                text,
                tree,
                &self.links,
            )),
            _ => None,
        };
    }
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LinkKey {
    page: usize,
    index: usize,
}

/// What an accessible node of the page does when it is pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Press {
    Link(LinkKey),
    /// The annotation with this id, which Tab reaches too when it is a sticky note.
    Annotation {
        id: String,
        focusable: bool,
    },
}

pub(crate) type PageAction = (accesskit::NodeId, Press);

/// An annotation that is no text box, as the accessible page reads it after the page's text.
#[derive(Clone)]
pub(crate) struct Remark {
    pub id: String,
    pub page: usize,
    pub role: Role,
    pub name: String,
    pub rect: [f64; 4],
    /// Keyboard focus stands on this sticky note.
    pub focused: bool,
}

#[derive(Clone, Copy)]
enum Drag {
    Text,
    /// A click is still possible while within Stable's five-pixel slop.
    Link(Point<Pixels>, LinkKey),
}

#[derive(Clone, Default)]
pub(crate) struct Layer {
    pages: BTreeMap<usize, Page>,
    /// What opens the attached files on a page, once their list is read.
    files: Option<Arc<Files>>,
    /// Selected pages that left the viewport. Only their text survives, so
    /// the old page's hit boxes and links can never take pointer input.
    retained: BTreeMap<usize, Arc<Inventory>>,
    /// Selected off-screen pages omitted from `retained` by the text budget so
    /// Copy reads them in bounded portions instead of silently dropping text.
    deferred: BTreeSet<usize>,
    /// Selected pages outside the viewport whose text could not be read.
    unread: BTreeSet<usize>,
    /// True when `select_all_document` spans off-screen pages to be streamed on Copy.
    streamed_all: bool,
    pending: Option<(u64, usize, Read)>,
    pub read_notes: bool,
    /// Set for a DjVu: the pages whose raw image is turned to show upright, by degrees. Such a
    /// document has text to read, but no structure, notes or links.
    pub djvu_turns: Option<Arc<BTreeMap<u32, u16>>>,
    range: Option<(End, End)>,
    drag: Option<Drag>,
    focused_link: Option<LinkKey>,
    // GPUI's debug tree omits the AccessKit node's active descendant. Share
    // the emitted id with tests across the prepaint snapshot.
    #[cfg(test)]
    pub(crate) active_descendant: std::rc::Rc<std::cell::Cell<Option<accesskit::NodeId>>>,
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
    #[cfg(test)]
    pub fn place(&mut self, placements: impl Iterator<Item = Placement>) {
        self.place_with_clips(placements.map(|placement| (placement, None)));
    }

    pub fn place_with_clips(
        &mut self,
        placements: impl Iterator<Item = (Placement, Option<Vec<Bounds<Pixels>>>)>,
    ) {
        let mut old = std::mem::take(&mut self.pages);
        let turns = self.djvu_turns.clone();
        for (placement, painted) in placements {
            let number = placement.number;
            let mut page = old.remove(&number).unwrap_or_else(|| {
                self.deferred.remove(&number);
                Page {
                    placement,
                    painted: None,
                    state: self
                        .retained
                        .remove(&number)
                        .map_or(State::Waiting, |mut text| {
                            // Text read off the page had no view box to index by.
                            if let Some(text) = Arc::get_mut(&mut text) {
                                text.index_search(placement.view);
                                text.place_zones(placement.view, turn_of(&turns, number));
                            }
                            State::Ready(text)
                        }),
                    notes: Arc::default(),
                    next_index: Some(0),
                    link_index: Some(0),
                    structure: None,
                    tagged_plan: None,
                    links: Arc::default(),
                    fields: Arc::default(),
                }
            });
            page.placement = placement;
            page.painted = painted;
            self.pages.insert(number, page);
        }
        if let Some((a, b)) = self.range {
            let span = a.page.min(b.page)..=a.page.max(b.page);
            for (number, page) in old {
                if span.contains(&number)
                    && let State::Ready(text) = page.state
                {
                    let cost = text.retained_bytes();
                    if !self.streamed_all
                        && self.retained_text_bytes() + cost <= RETAINED_TEXT_BYTES
                        && self.text_bytes() + cost <= TEXT_BYTES
                    {
                        self.retained.insert(number, text);
                    } else {
                        self.deferred.insert(number);
                    }
                }
            }
        }
    }

    /// The document's attached files. A changed document gets a new layer.
    pub fn link_files(&mut self, files: &[crate::output::attachments::Attachment]) {
        if self.files.is_some() {
            return;
        }
        let files = Files::new(files);
        for page in self.pages.values_mut() {
            // The others follow when their own links are read.
            if page.link_index.is_none() {
                page.link_files(&files);
            }
        }
        self.files = Some(Arc::new(files));
    }

    /// This view has read all the text on `number`, and there is some. A page it has not read, or only
    /// in part, counts as one without.
    pub fn has_text_on(&self, number: usize) -> bool {
        self.status(number) == TextStatus::Ready
    }

    pub fn reading(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(test)]
    pub fn awaits(&self, request_id: u64) -> bool {
        self.pending.is_some_and(|(sent, _, _)| sent == request_id)
    }

    /// Withdrawal leaves the cursor untouched. A later request considers only
    /// pages still in view or needed by the selection.
    pub fn cancelled(&mut self, request_id: u64) {
        self.pending.take_if(|(sent, _, _)| *sent == request_id);
    }

    fn next_read(&self, page: &Page) -> Option<(Read, u8)> {
        if matches!(page.state, State::Waiting) {
            return Some((Read::Text, 0));
        }
        if self.djvu_turns.is_some() {
            return None;
        }
        if let Some(start) = page.next_index.filter(|_| self.read_notes) {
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
    /// past before a Shift-click put them in the range. Stops requesting once
    /// the off-screen retained budget is reached or when `select_all_document`
    /// is active; remaining off-screen pages stream in portions on Copy.
    fn missing(&self) -> impl Iterator<Item = usize> + '_ {
        let allow_eager = !self.streamed_all && self.retained_text_bytes() < RETAINED_TEXT_BYTES;
        self.range
            .filter(|(a, b)| allow_eager && a != b)
            .into_iter()
            .flat_map(|(a, b)| a.page.min(b.page)..=a.page.max(b.page))
            .filter(|number| {
                !self.pages.contains_key(number)
                    && !self.retained.contains_key(number)
                    && !self.deferred.contains(number)
                    && !self.unread.contains(number)
            })
    }

    pub fn request(&mut self, request_id: u64, preferred: usize) -> Option<Value> {
        if self.reading() {
            return None;
        }
        // Visible text first, then the text a selection waits for.
        let (number, read) = self
            .pages
            .iter()
            .filter_map(|(&number, page)| {
                self.next_read(page)
                    .map(|(read, rank)| (number, read, rank * 2))
            })
            .chain(self.missing().map(|number| (number, Read::Text, 1)))
            .min_by_key(|(number, _, rank)| (*rank, number.abs_diff(preferred)))
            .map(|(number, read, _)| (number, read))?;
        let query = match read {
            Read::Text if self.djvu_turns.is_some() => super::djvu_text_query(number as u32),
            Read::Text => super::text_query(number as u32),
            Read::Structure => json!({"kind": "structure", "pageNumber": number}),
            Read::Annotations { start, .. } => json!({
                "kind":"annotations", "pageNumber":number, "intent":"display", "startIndex":start
            }),
            Read::Resolve(link) => self.pages[&number].links[link].target.query()?,
        };
        self.pending = Some((request_id, number, read));
        Some(query)
    }

    /// Even pages read solely for an offscreen selection can later become visible.
    pub fn pending_text_box(&self, pages: &[crate::layout::PageBox]) -> Option<([f64; 4], u16)> {
        let (_, number, Read::Text) = self.pending? else {
            return None;
        };
        let view = pages.get(number.checked_sub(1)?)?.view_box;
        Some((view, turn_of(&self.djvu_turns, number)))
    }

    /// Reads a DjVu page's text anew and answers, as its view session would.
    #[cfg(test)]
    pub fn answer_djvu_for_test(&mut self, number: usize, value: Value) {
        if let Some(page) = self.pages.get_mut(&number) {
            page.state = State::Waiting;
        }
        self.pending = Some((1, number, Read::Text));
        self.receive(
            1,
            PageData::decode(json!({"op": "page-text", "value": value})),
        );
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
            // A page that left the view and came back has not read its links again.
            Read::Resolve(link) => {
                if let Some(link) = Arc::make_mut(&mut page.links).get_mut(link) {
                    link.target = Target::None;
                }
            }
        }
    }

    /// Whether `page` still waits for `read`. A page that left the view during
    /// the read and came back starts over, so its cursors no longer match.
    fn owes(page: &Page, read: Read) -> bool {
        match read {
            Read::Text => matches!(page.state, State::Waiting),
            Read::Structure => page.structure.is_none(),
            Read::Annotations { start, notes: true } => page.next_index == Some(start),
            Read::Annotations {
                start,
                notes: false,
            } => page.link_index == Some(start),
            Read::Resolve(link) => page.links.get(link).is_some_and(|link| {
                matches!(link.target, Target::Reference(..) | Target::Named(_))
            }),
        }
    }

    /// The session has already checked the process epoch. The view can have
    /// scrolled during this read: a page that still waits for it keeps the
    /// answer, as asking again would hold back the tiles that scrolled in.
    /// Returns the page whose text arrived.
    pub fn receive(&mut self, request_id: u64, data: Option<PageData>) -> Option<usize> {
        let (_, number, read) = self.pending.take_if(|(sent, _, _)| *sent == request_id)?;
        if matches!(read, Read::Text) && self.missing().any(|missing| missing == number) {
            match data {
                Some(PageData::Text(text)) => {
                    let cost = text.retained_bytes();
                    if self.retained_text_bytes() + cost <= RETAINED_TEXT_BYTES
                        && self.text_bytes() + cost <= TEXT_BYTES
                    {
                        self.retained.insert(number, Arc::new(text));
                    } else {
                        self.deferred.insert(number);
                    }
                }
                _ => {
                    self.unread.insert(number);
                }
            }
            return None;
        }
        if !(self.pages.get(&number)).is_some_and(|page| Self::owes(page, read)) {
            return None;
        }
        match (read, data) {
            (
                Read::Annotations {
                    start,
                    notes: for_notes,
                },
                Some(PageData::Annotations(batch)),
            ) => {
                // Separate budgets so large notes never drop links or remaining
                // pagination batches, and links are bounded by bytes rather than 256.
                let mut note_left = NOTE_BYTES.saturating_sub(self.note_bytes());
                let mut link_left = LINK_BYTES.saturating_sub(self.link_bytes());
                let page = self.pages.get_mut(&number)?;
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
                let fields = Arc::make_mut(&mut page.fields);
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
                            let cost = note_bytes(&note);
                            if let Some(remaining) = note_left.checked_sub(cost) {
                                note_left = remaining;
                                notes.push(note);
                            }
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
                            let cost = link_bytes(&link);
                            if let Some(remaining) = link_left.checked_sub(cost) {
                                link_left = remaining;
                                links.push(link);
                            }
                        }
                        Annotation::Widget {
                            rect: Some(rect),
                            password: false,
                            field_type: Some(kind),
                            read_only: false,
                            push_button: false,
                        } if for_links && matches!(kind.as_str(), "Tx" | "Ch" | "Btn") => {
                            if let Some(remaining) = link_left.checked_sub(size_of_val(&rect)) {
                                link_left = remaining;
                                fields.push(rect);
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
                    if next.is_none()
                        && let Some(files) = &self.files
                    {
                        page.link_files(files);
                    }
                    if page.structure.as_ref().and_then(Option::as_ref).is_some() {
                        page.refresh_tagged_plan(number);
                    }
                }
                None
            }
            (Read::Structure, Some(PageData::Structure(tree))) => {
                let page = self.pages.get_mut(&number)?;
                page.structure = Some(tree.map(Arc::new));
                page.refresh_tagged_plan(number);
                None
            }
            (Read::Resolve(link), data) => {
                let page = self.pages.get_mut(&number)?;
                Arc::make_mut(&mut page.links)[link].target.resolve(data);
                if page.structure.as_ref().and_then(Option::as_ref).is_some() {
                    page.refresh_tagged_plan(number);
                }
                None
            }
            (Read::Text, data) => {
                let next_state = match data {
                    Some(PageData::Text(mut text)) => {
                        let view = self.pages[&number].placement.view;
                        text.index_search(view);
                        text.place_zones(view, turn_of(&self.djvu_turns, number));
                        let cost = text.retained_bytes();
                        // Evict off-screen retained pages furthest from this visible
                        // page before ever refusing a visible page's text.
                        while self.text_bytes() + cost > TEXT_BYTES && !self.retained.is_empty() {
                            let Some(&victim) =
                                self.retained.keys().max_by_key(|&&p| p.abs_diff(number))
                            else {
                                break;
                            };
                            self.retained.remove(&victim);
                            if self.range.is_some_and(|(a, b)| {
                                (a.page.min(b.page)..=a.page.max(b.page)).contains(&victim)
                            }) {
                                self.deferred.insert(victim);
                            }
                        }
                        let used = self.text_bytes();
                        let fits_shared = used + cost <= TEXT_BYTES;
                        let fits_dense_visible =
                            self.retained.is_empty() && used + cost <= MAX_SINGLE_PAGE_TEXT_BYTES;
                        if fits_shared || fits_dense_visible {
                            State::Ready(Arc::new(text))
                        } else {
                            State::Unavailable
                        }
                    }
                    _ => State::Unavailable,
                };
                let page = self.pages.get_mut(&number)?;
                page.state = next_state;
                if page.structure.as_ref().and_then(Option::as_ref).is_some() {
                    page.refresh_tagged_plan(number);
                }
                Some(number)
            }
            (read, _) => {
                let page = self.pages.get_mut(&number)?;
                Self::give_up(page, read);
                None
            }
        }
    }

    pub fn text_bytes(&self) -> usize {
        self.pages
            .values()
            .map(|page| match &page.state {
                State::Ready(text) => text.retained_bytes(),
                _ => 0,
            })
            .sum::<usize>()
            + self.retained_text_bytes()
    }

    fn retained_text_bytes(&self) -> usize {
        self.retained
            .values()
            .map(|text| text.retained_bytes())
            .sum::<usize>()
    }

    pub fn note_bytes(&self) -> usize {
        self.pages
            .values()
            .map(|page| page.notes.iter().map(note_bytes).sum::<usize>())
            .sum()
    }

    pub fn link_bytes(&self) -> usize {
        self.pages
            .values()
            .map(|page| {
                page.links.iter().map(link_bytes).sum::<usize>()
                    + size_of_val(page.fields.as_slice())
            })
            .sum()
    }

    pub fn bytes(&self) -> usize {
        self.text_bytes() + self.note_bytes() + self.link_bytes()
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
            .find(|page| page.painted_contains(position))?
            .placement;
        Some((place.number, place.pdf_point(position)))
    }

    /// Window-space painted bands for `number` (all of `placement.bounds` for a
    /// complete page, or only the painted sharp rows on a partially revealed page).
    pub fn painted_bounds(&self, number: usize) -> &[Bounds<Pixels>] {
        self.pages.get(&number).map_or(&[], Page::painted_slices)
    }

    /// Painted bands only when `number` is partially revealed (`None` for a full page).
    pub fn partial_painted_bounds(&self, number: usize) -> Option<&[Bounds<Pixels>]> {
        self.pages.get(&number)?.painted.as_deref()
    }

    /// Whether `position` falls inside a painted area of placed page `number`.
    pub fn painted_contains(&self, number: usize, position: Point<Pixels>) -> bool {
        self.pages
            .get(&number)
            .is_some_and(|page| page.painted_contains(position))
    }

    /// Where a placed page is in the window, while it is laid out.
    pub fn placement(&self, number: usize) -> Option<Placement> {
        self.pages.get(&number).map(|page| page.placement)
    }

    /// The one-based pages laid out now, in order.
    pub fn placed_pages(&self) -> impl Iterator<Item = usize> {
        self.pages.keys().copied()
    }

    /// A window position in the PDF space of page `number`, even off the page.
    pub fn pdf_point_on(&self, number: usize, position: Point<Pixels>) -> Option<[f64; 2]> {
        Some(self.pages.get(&number)?.placement.pdf_point(position))
    }

    pub fn link_key(&self, position: Point<Pixels>) -> Option<LinkKey> {
        let (number, point) = self.pdf_point(position)?;
        self.pages[&number]
            .links
            .iter()
            .enumerate()
            .find_map(|(index, link)| {
                (contains(link.rect, point) && matches!(link.target, Target::Ready(_))).then_some(
                    LinkKey {
                        page: number,
                        index,
                    },
                )
            })
    }

    /// Whether `position` is on a form field that a reader would fill in.
    pub fn form_field_at(&self, position: Point<Pixels>) -> bool {
        self.pdf_point(position).is_some_and(|(number, point)| {
            let fields = &self.pages[&number].fields;
            fields.iter().any(|&rect| contains(rect, point))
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

    /// Boxes around the text of the page under `position`, in window coordinates.
    pub fn text_boxes(&self, position: Point<Pixels>) -> Vec<Bounds<Pixels>> {
        let Some((number, _)) = self.pdf_point(position) else {
            return Vec::new();
        };
        let page = &self.pages[&number];
        let State::Ready(text) = &page.state else {
            return Vec::new();
        };
        let at = |x: f64, y: f64| point(px(x as f32), px(y as f32));
        (text.runs.iter())
            .filter_map(|run| window_rect(page.placement, &[run.area()]))
            .map(|[x0, y0, x1, y1]| Bounds::from_corners(at(x0, y0), at(x1, y1)))
            .filter(|area| {
                page.painted_slices()
                    .iter()
                    .any(|band| band.intersects(area))
            })
            .collect()
    }

    /// Whether a read still owed can change `cursor(position)`. Beside every page, `current` decides.
    pub fn cursor_pending(&self, position: Point<Pixels>, current: usize) -> bool {
        let hit = self.pdf_point(position);
        let Some(page) = self.pages.get(&hit.map_or(current, |(number, _)| number)) else {
            return true;
        };
        match self.next_read(page) {
            None => false,
            Some((Read::Resolve(_), _)) => hit.is_some_and(|(_, at)| {
                (page.links.iter())
                    .any(|link| contains(link.rect, at) && link.target.query().is_some())
            }),
            Some(_) => true,
        }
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
        self.visible_selected()
            .iter()
            .any(|(number, range)| *number == page && range.bytes.contains(&byte))
    }

    pub fn link_bounds(&self, key: LinkKey) -> Option<Bounds<Pixels>> {
        let page = self.pages.get(&key.page)?;
        let [l, b, r, t] = page.links.get(key.index)?.rect;
        let rect = bounds_of(&[[l, t, r, t, l, b, r, b]], page.placement.matrix, 1.)?;
        let at = |x: f64, y: f64| point(px(x as f32), px(y as f32));
        let raw = Bounds::from_corners(at(rect.x0, rect.y0), at(rect.x1, rect.y1));
        match &page.painted {
            None => Some(raw.intersect(&page.placement.bounds)),
            Some(bands) => bands
                .iter()
                .map(|band| raw.intersect(band))
                .filter(|clipped| !clipped.is_empty())
                .reduce(|a, b| a.union(&b)),
        }
    }

    pub fn link_target(&self, key: LinkKey) -> Option<LinkTarget> {
        match &self.pages.get(&key.page)?.links.get(key.index)?.target {
            Target::Ready(target) => Some(target.clone()),
            _ => None,
        }
    }

    pub fn focused_link(&self) -> Option<LinkKey> {
        self.focused_link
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
        self.deferred.clear();
        self.unread.clear();
        self.streamed_all = false;
        let anchor = self.hit(position);
        self.range = anchor.map(|anchor| {
            let State::Ready(text) = &self.pages[&anchor.page].state else {
                return (anchor, anchor);
            };
            if clicks < 2 {
                return (anchor, anchor);
            }
            let letter = self
                .pdf_point(position)
                .and_then(|(_, point)| text.letter_at(point))
                .unwrap_or(anchor.offset);
            let (start, end) = if clicks == 2 {
                text.word_at(letter)
            } else {
                text.line_at(letter)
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

    /// Where a link is pressed, until the press moves far enough to select.
    pub fn pressed_link(&self) -> Option<Point<Pixels>> {
        match self.drag {
            Some(Drag::Link(start, _)) => Some(start),
            _ => None,
        }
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
        self.streamed_all = false;
        let pages = anchor.page.min(focus.page)..=anchor.page.max(focus.page);
        self.retained.retain(|number, _| pages.contains(number));
        self.deferred.retain(|number| pages.contains(number));
        self.unread.retain(|number| pages.contains(number));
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
        self.deferred.clear();
        self.unread.clear();
        self.streamed_all = false;
    }

    /// True once a non-empty selection is ready to copy, either completely in
    /// memory or backed by deferred/whole-document pages streamed on Copy.
    pub fn has_selection(&self) -> bool {
        let Some((a, b)) = self.range.filter(|(a, b)| a != b) else {
            return false;
        };
        if self.holds_selected_text(a.min(b), a.max(b)) {
            return true;
        }
        if self.streamed_all {
            return true;
        }
        let span = a.page.min(b.page)..=a.page.max(b.page);
        let has_deferred = self.deferred.iter().any(|p| span.contains(p))
            || self.retained_text_bytes() >= RETAINED_TEXT_BYTES;
        has_deferred && self.missing().next().is_none()
    }

    /// Whether `selected` finds text. The controls ask on every frame, so the pages between the ends,
    /// which are selected whole, are not sliced and get no quads.
    fn holds_selected_text(&self, first: End, last: End) -> bool {
        let mut found = false;
        for number in first.page..=last.page {
            let Some(text) = self.resident(number) else {
                return false;
            };
            found |= if number == first.page || number == last.page {
                let Some(selected) = self.slice_page(text, number, first, last) else {
                    return false;
                };
                !selected.text.is_empty()
            } else {
                text.end_offset() > 0
            };
        }
        found
    }

    /// The text of a page, while it is placed or the selection keeps it.
    pub fn resident(&self, number: usize) -> Option<&Inventory> {
        self.resident_arc(number).map(Arc::as_ref)
    }

    pub fn resident_arc(&self, number: usize) -> Option<&Arc<Inventory>> {
        match self.pages.get(&number).map(|p| &p.state) {
            Some(State::Ready(text)) => Some(text),
            _ => self.retained.get(&number),
        }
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
        self.deferred.clear();
        self.unread.clear();
        self.streamed_all = false;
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

    /// Selects every page `1..=page_count` of a document without eagerly
    /// caching all pages in `retained`; off-screen pages stream in portions on Copy.
    pub fn select_all_document(&mut self, page_count: usize) -> bool {
        if page_count == 0 {
            return false;
        }
        if page_count == 1
            || (1..=page_count)
                .all(|n| matches!(self.pages.get(&n).map(|p| &p.state), Some(State::Ready(_))))
        {
            return self.select_all();
        }
        self.end();
        self.retained.clear();
        self.deferred.clear();
        self.unread.clear();
        self.streamed_all = true;
        self.range = Some((
            End { page: 1, offset: 0 },
            End {
                page: page_count,
                offset: usize::MAX,
            },
        ));
        true
    }

    fn slice_page<'a>(
        &'a self,
        text: &'a Inventory,
        number: usize,
        first: End,
        last: End,
    ) -> Option<Selection<'a>> {
        let start = if number == first.page {
            first.offset.min(text.end_offset())
        } else {
            0
        };
        let end = if number == last.page {
            last.offset.min(text.end_offset())
        } else {
            text.end_offset()
        };
        text.select(start, end).ok()
    }

    /// Currently visible pages intersecting the selection, for live highlight paint.
    pub fn visible_selected(&self) -> Vec<(usize, Selection<'_>)> {
        let Some((a, b)) = self.range.filter(|(a, b)| a != b) else {
            return Vec::new();
        };
        let (first, last) = (a.min(b), a.max(b));
        let mut result = Vec::new();
        for (&number, page) in self.pages.range(first.page..=last.page) {
            let State::Ready(text) = &page.state else {
                continue;
            };
            if let Some(selected) = self.slice_page(text, number, first, last)
                && !selected.text.is_empty()
            {
                result.push((number, selected));
            }
        }
        result
    }

    /// The same ranges drive live paint, clipboard and future markup when every
    /// page in the range is resident in memory.
    pub fn selected(&self) -> Vec<(usize, Selection<'_>)> {
        let Some((a, b)) = self.range.filter(|(a, b)| a != b) else {
            return Vec::new();
        };
        let (first, last) = (a.min(b), a.max(b));
        let mut result = Vec::new();
        for number in first.page..=last.page {
            let Some(text) = self.resident(number) else {
                return Vec::new();
            };
            let Some(selected) = self.slice_page(text, number, first, last) else {
                return Vec::new();
            };
            if !selected.text.is_empty() {
                result.push((number, selected));
            }
        }
        result
    }

    /// The first and last page the selection takes text from. A selection that only touches the
    /// end of one page or the start of the next takes none from it.
    pub fn copied_pages(&self) -> Option<(usize, usize)> {
        let (a, b) = self.range.filter(|(a, b)| a != b)?;
        let (first, last) = (a.min(b), a.max(b));
        let blank = |number: usize| {
            (number == last.page && last.offset == 0)
                || self
                    .resident(number)
                    .and_then(|text| self.slice_page(text, number, first, last))
                    .is_some_and(|selection| selection.text.trim().is_empty())
        };
        let start = (first.page..=last.page).find(|&number| !blank(number))?;
        let end = (start..=last.page).rfind(|&number| !blank(number))?;
        Some((start, end))
    }

    /// Plans how Copy should read the current selection without double-buffering
    /// or silently dropping pages.
    pub fn copy_plan(&self) -> CopyPlan {
        let Some((a, b)) = self.range.filter(|(a, b)| a != b) else {
            return CopyPlan::Empty;
        };
        let (mut first, mut last) = (a.min(b), a.max(b));
        // Exclude touched boundaries before choosing the read path. A whole
        // selected page with no mapped characters still needs its warning.
        if last.offset == 0 && self.resident(last.page).is_none_or(|p| p.end_offset() != 0) {
            last = End {
                page: last.page - 1,
                offset: usize::MAX,
            };
        }
        if first.offset > 0
            && self
                .resident(first.page)
                .is_some_and(|p| first.offset == p.end_offset())
        {
            first = End {
                page: first.page + 1,
                offset: 0,
            };
        }
        if first.page > last.page {
            return CopyPlan::Empty;
        }
        let slice = |number| {
            let inv = self.resident(number)?;
            let selected = self.slice_page(inv, number, first, last)?;
            Some((
                selected.text,
                inv.incomplete_for_copy(selected.text, first.page != last.page),
            ))
        };

        let needs_stream = self.streamed_all
            || (first.page..=last.page).any(|number| {
                self.resident(number).is_none()
                    && !self.unread.contains(&number)
                    && !matches!(
                        self.pages.get(&number).map(|p| &p.state),
                        Some(State::Unavailable)
                    )
            });

        if needs_stream {
            let cached = |page| {
                slice(page).map(|(text, incomplete)| CopyPage {
                    text: text.to_owned(),
                    incomplete,
                })
            };
            return CopyPlan::Portioned(CopyRequest {
                first_page: first.page,
                first_offset: first.offset,
                last_page: last.page,
                last_offset: (last.offset != usize::MAX).then_some(last.offset),
                first_text: cached(first.page),
                last_text: if first.page != last.page {
                    cached(last.page)
                } else {
                    None
                },
            });
        }

        let mut outcome = CopyOutcome::default();
        for number in first.page..=last.page {
            let (text, incomplete) = slice(number).unwrap_or(("", true));
            if !text.is_empty() {
                if !outcome.text.is_empty() {
                    outcome.text.push('\n');
                }
                outcome.text.push_str(text);
            }
            outcome.record(number, text, incomplete);
        }
        CopyPlan::Immediate(outcome)
    }

    /// The selected words as one search query: only within one page, and only
    /// while they are short enough to be a query.
    pub fn selected_phrase(&self) -> Option<Phrase> {
        let (a, b) = self.range.filter(|(a, b)| a != b)?;
        let (first, last) = (a.min(b), a.max(b));
        if self.streamed_all || first.page != last.page {
            return None;
        }
        let page = self.resident(first.page)?;
        let selected = self.slice_page(page, first.page, first, last)?;
        // A line break can weigh more than the space it becomes.
        if selected.utf16.len() > 4 * MAX_PHRASE {
            return None;
        }
        let (words, at) = page.searchable_span(&selected);
        let text = one_line(words);
        if text.is_empty() || text.chars().count() > MAX_PHRASE {
            return None;
        }
        Some(Phrase {
            text,
            page: first.page as u32,
            at,
        })
    }

    #[cfg(test)]
    pub fn copy_text(&self) -> String {
        let selected = self.selected();
        let cap: usize = selected.iter().map(|(_, s)| s.text.len()).sum::<usize>()
            + selected.len().saturating_sub(1);
        let mut out = String::with_capacity(cap);
        for (_, sel) in selected {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(sel.text);
        }
        out
    }

    /// A search match's quads on a displayed page.
    pub fn mark_quads(&self, mark: &Mark) -> Option<Vec<[f64; 8]>> {
        let State::Ready(text) = &self.pages.get(&mark.page)?.state else {
            return None;
        };
        if self.djvu_turns.is_some() {
            return text.zone_quads(mark.hit);
        }
        let (start, end) =
            text.visual_hit_range(mark.visuals, mark.query, mark.results, mark.hit)?;
        text.mark_quads(start, end)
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

    /// Whether `mark` intersects at least one painted area of its placed page.
    #[cfg(test)]
    pub fn mark_visible(&self, mark: &Mark) -> bool {
        let Some(page) = self.pages.get(&mark.page) else {
            return false;
        };
        let Some(quads) = self.mark_quads(mark) else {
            return false;
        };
        let Some([x0, y0, x1, y1]) = window_rect(page.placement, &quads) else {
            return false;
        };
        let rect = Bounds::from_corners(
            point(px(x0 as f32), px(y0 as f32)),
            point(px(x1 as f32), px(y1 as f32)),
        );
        page.painted_slices()
            .iter()
            .any(|band| band.intersects(&rect))
    }

    pub fn paint(&self, window: &mut Window, marks: &[Mark]) {
        for mark in marks {
            if let Some(quads) = self.mark_quads(mark)
                && let Some(page) = self.pages.get(&mark.page)
            {
                let color = if mark.current { CURRENT_MARK } else { MARK };
                #[expect(clippy::disallowed_methods, reason = "document: colour")]
                paint_at_color_clipped(
                    window,
                    page.placement,
                    page.painted_slices(),
                    &quads,
                    rgba(color).into(),
                );
            }
        }
        for (number, selection) in self.visible_selected() {
            self.paint_quads(window, number, &selection.quads, 0x357cf56b);
        }
        if let Some(bounds) = self.focused_link.and_then(|key| self.link_bounds(key)) {
            // A double outline stays visible on light and dark PDF content.
            for (pad, color) in [(4., 0xffffff), (2., 0x163e60)] {
                #[expect(clippy::disallowed_methods, reason = "document: colour, paint")]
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

    /// Computes PDF-space quads for a Text Review paragraph on `page` without mutating
    /// selection or search state.
    pub fn review_paragraph_quads(
        &self,
        page: usize,
        preceding: &[&str],
        source: &str,
    ) -> Vec<[f64; 8]> {
        let Some(State::Ready(text)) = self.pages.get(&page).map(|p| &p.state) else {
            return Vec::new();
        };
        text.review_paragraph_quads(preceding, source)
    }

    /// Computes window-space bounding rects (`[x0, y0, x1, y1]`) for `quads` on a placed `page`.
    pub fn review_quad_rects(&self, page: usize, quads: &[[f64; 8]]) -> Vec<[f64; 4]> {
        let Some(page) = self.pages.get(&page) else {
            return Vec::new();
        };
        quads
            .iter()
            .filter_map(|quad| window_rect(page.placement, std::slice::from_ref(quad)))
            .collect()
    }

    /// Paints transient page-space quads on `page` with a theme colour, clipped to painted areas.
    pub fn paint_highlight(
        &self,
        window: &mut Window,
        page: usize,
        quads: &[[f64; 8]],
        color: gpui::Hsla,
    ) {
        if let Some(page) = self.pages.get(&page) {
            paint_at_color_clipped(window, page.placement, page.painted_slices(), quads, color);
        }
    }

    fn paint_quads(&self, window: &mut Window, number: usize, quads: &[[f64; 8]], color: u32) {
        if let Some(page) = self.pages.get(&number) {
            #[expect(clippy::disallowed_methods, reason = "document: colour")]
            paint_at_color_clipped(
                window,
                page.placement,
                page.painted_slices(),
                quads,
                rgba(color).into(),
            );
        }
    }

    pub fn select_accessible(&mut self, anchor: (usize, usize), focus: (usize, usize)) -> bool {
        let endpoint = |(page, byte)| {
            let offset = self.resident(page)?.utf16_at_byte(byte)?;
            Some(End { page, offset })
        };
        let (Some(anchor_end), Some(focus_end)) = (endpoint(anchor), endpoint(focus)) else {
            return false;
        };
        // A tagged scalar can fall inside an indivisible glyph or DjVu zone.
        // Require the exact slice Copy and markup would use, without widening.
        let (first, last) = (anchor_end.min(focus_end), anchor_end.max(focus_end));
        let exact = |page| {
            self.resident(page)
                .and_then(|text| self.slice_page(text, page, first, last))
                .is_some_and(|slice| {
                    (page != first.page || slice.utf16.start == first.offset)
                        && (page != last.page || slice.utf16.end == last.offset)
                })
        };
        if !exact(first.page) || (first.page != last.page && !exact(last.page)) {
            return false;
        }
        self.end();
        self.set_focus(anchor_end, focus_end);
        true
    }

    /// As in M03, supply real descendants for the platform accessibility
    /// interfaces. Node IDs stay stable through zoom and view rotation.
    /// Each page's annotations follow its text.
    /// A reader without a selection has a caret at the top of the `current` page: NVDA starts to
    /// read there, and says the first line after a turn.
    /// Returns each link and annotation node with what it opens.
    #[allow(clippy::too_many_arguments)]
    pub fn accessible(
        &self,
        document: u64,
        current: usize,
        scale: f32,
        edits: NoteEdits,
        strings: &crate::shell::catalog::Strings,
        labels: &crate::page_labels::PageLabels,
        builder: &mut A11ySubtreeBuilder,
    ) -> (Vec<PageAction>, Vec<PublishedRun>) {
        let mut runs = Vec::new();
        let mut actions = Vec::new();
        let mut selection = self.reading_selection();
        let device = |px: Pixels| f64::from(f32::from(px) * scale);
        let mut sheets = builder.parent_node().children().to_vec();
        let mut focused = None;
        let mut waiting = None;
        for (&number, page) in &self.pages {
            let b = page.placement.bounds;
            let page_rect = accesskit::Rect {
                x0: device(b.left()),
                y0: device(b.top()),
                x1: device(b.right()),
                y1: device(b.bottom()),
            };
            let name = LinkTarget::Page(number, Default::default()).label(strings, labels);
            let mut inside = Vec::new();
            'text: {
                if let Some(plan) = &page.tagged_plan {
                    plan.emit(
                        document,
                        number,
                        page.placement,
                        scale,
                        page_rect,
                        builder,
                        &mut selection,
                        &mut actions,
                        &mut runs,
                        &mut inside,
                        |key| {
                            let Target::Ready(target) = &page.links.get(key.index)?.target else {
                                return None;
                            };
                            Some(target.label(strings, labels))
                        },
                        |key| {
                            self.link_bounds(key)
                                .map(|rect| bounds_to_accesskit(rect, scale))
                        },
                    );
                    // Tags that name no text on this page, as after OCR of a tagged scan, leave
                    // its text to be read as that of a page without tags.
                    if plan.speaks() {
                        break 'text;
                    }
                }
                let text = match &page.state {
                    State::Waiting => break 'text,
                    State::Ready(text) if !text.text().trim().is_empty() => Some(text),
                    State::Ready(text) if !text.incomplete() => {
                        let id = builder.synthetic_node_id((document, number, "no text"));
                        let printed = labels.label(number).unwrap_or_else(|| number.to_string());
                        let text = strings
                            .text("ocr.noTextPagesOne")
                            .replace("{page}", &printed);
                        let mut node = status::node(Voice::Status, text);
                        node.set_bounds(page_rect);
                        if builder.push_child(id, node) {
                            inside.push(id);
                        }
                        None
                    }
                    _ => None,
                };
                if page.tagged_plan.is_none()
                    && page.structure.as_ref().and_then(Option::as_ref).is_some()
                {
                    break 'text;
                }
                if let Some(text) = text {
                    let nodes =
                        text.text_nodes(page.placement.matrix, scale, page_rect, MAX_ELEMENTS);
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
                        let published = PublishedRun::from_untagged(
                            number,
                            id,
                            start,
                            node.character_lengths(),
                        );
                        let mut mapped = selection;
                        if let Some(range) = &mut mapped {
                            range.run(number, id, start, node.character_lengths());
                        }
                        if builder.push_child(id, node) {
                            selection = mapped;
                            runs.push(published);
                            inside.push(id);
                        }
                    }
                }
                // Untagged links still open their page when they sit in a painted area.
                for (index, link) in page.links.iter().enumerate() {
                    let Target::Ready(target) = &link.target else {
                        continue;
                    };
                    let key = LinkKey {
                        page: number,
                        index,
                    };
                    if actions.iter().any(|(_, press)| *press == Press::Link(key)) {
                        continue;
                    }
                    let Some(visible) = self.link_bounds(key) else {
                        continue;
                    };
                    let id = builder.synthetic_node_id((document, number, "link", index));
                    let mut node = accesskit::Node::new(Role::Link);
                    node.set_label(target.label(strings, labels));
                    node.add_action(accesskit::Action::Click);
                    node.add_action(accesskit::Action::Focus);
                    node.set_bounds(bounds_to_accesskit(visible, scale));
                    actions.push((id, Press::Link(key)));
                    if builder.push_child(id, node) {
                        inside.push(id);
                    }
                }
            }
            let saved = page.notes.iter().filter(|note| {
                !edits
                    .removed
                    .iter()
                    .any(|(page, name)| *page == note.page && name == &note.name)
            });
            for note in saved.chain(edits.added.iter().filter(|note| note.page == number)) {
                let Some(rect) = clipped_pdf_rect(page, note.rect, scale, false) else {
                    continue;
                };
                let id =
                    builder.synthetic_node_id((document, "note", note.page, note.name.clone()));
                let mut node = accesskit::Node::new(Role::Note);
                node.set_label(strings.text("annotations.text"));
                // AT-SPI exposes a Note as a comment without the Text interface.
                // Its description is readable independently of the page text.
                node.set_description(note.text.clone());
                node.set_value(note.text.clone());
                node.set_bounds(rect);
                if builder.push_child(id, node) {
                    inside.push(id);
                }
            }
            for remark in edits.remarks.iter().filter(|remark| remark.page == number) {
                let focusable = remark.role == Role::Button;
                let Some(rect) = clipped_pdf_rect(page, remark.rect, scale, focusable) else {
                    continue;
                };
                let id = builder.synthetic_node_id((document, "annotation", remark.id.as_str()));
                let mut node = accesskit::Node::new(remark.role);
                node.set_label(remark.name.as_str());
                node.set_bounds(rect);
                node.add_action(accesskit::Action::Click);
                if focusable {
                    node.add_action(accesskit::Action::Focus);
                }
                if builder.push_child(id, node) {
                    inside.push(id);
                    if remark.focused {
                        focused = Some(id);
                    }
                    let press = Press::Annotation {
                        id: remark.id.clone(),
                        focusable,
                    };
                    actions.push((id, press));
                }
            }
            let id = builder.synthetic_node_id((document, number, "page"));
            let mut sheet = accesskit::Node::new(Role::Group);
            sheet.set_label(name);
            sheet.set_bounds(page_rect);
            sheet.set_children(inside);
            if builder.push_child(id, sheet) {
                sheets.push(id);
                // NVDA asks once, when the focus comes, whether an element has text. Until there is
                // some, the focus is on the page, and then it comes to the document anew.
                if number == current && matches!(page.state, State::Waiting) {
                    waiting = Some(id);
                }
            }
        }
        let focused = actions
            .iter()
            .find(|(_, press)| matches!(press, Press::Link(key) if Some(*key) == self.focused_link))
            .map(|(id, _)| *id)
            .or(focused)
            .or(waiting.filter(|_| runs.is_empty()));
        if let Some(id) = focused {
            builder.parent_node().set_active_descendant(id);
        }
        let top = || {
            let run = runs.iter().find(|run| run.page == current)?;
            let caret = accesskit::TextPosition {
                node: run.id,
                character_index: 0,
            };
            Some(accesskit::TextSelection {
                anchor: caret,
                focus: caret,
            })
        };
        let selection = selection.and_then(reading::Reading::finish);
        if let Some(selection) = selection.or_else(top) {
            builder.parent_node().set_text_selection(selection);
        }
        builder.parent_node().set_children(sheets);
        #[cfg(test)]
        self.active_descendant
            .set(builder.parent_node().active_descendant());
        (actions, runs)
    }
}

fn turn_of(turns: &Option<Arc<BTreeMap<u32, u16>>>, number: usize) -> u16 {
    turns
        .as_ref()
        .and_then(|turns| turns.get(&(number as u32)))
        .copied()
        .unwrap_or(0)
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
const CURRENT_MARK: u32 = 0xff8c0090;
const MARK: u32 = 0xffd23f5c;

/// A search match, on a page of the layer or on a picture that outlives its page's text.
pub(crate) fn paint_mark(
    window: &mut Window,
    placement: Placement,
    quads: &[[f64; 8]],
    current: bool,
) {
    paint_at(
        window,
        placement,
        quads,
        if current { CURRENT_MARK } else { MARK },
    );
}

/// Fills page-space quads on a placed page, clipped to the page.
fn paint_at(window: &mut Window, placement: Placement, quads: &[[f64; 8]], color: u32) {
    #[expect(clippy::disallowed_methods, reason = "document: colour")]
    paint_at_color(window, placement, quads, rgba(color).into());
}

/// Fills page-space quads on a placed page with an [`gpui::Hsla`] theme colour, clipped to the page.
pub(crate) fn paint_at_color(
    window: &mut Window,
    placement: Placement,
    quads: &[[f64; 8]],
    color: gpui::Hsla,
) {
    paint_at_color_clipped(
        window,
        placement,
        std::slice::from_ref(&placement.bounds),
        quads,
        color,
    );
}

fn paint_at_color_clipped(
    window: &mut Window,
    placement: Placement,
    clips: &[Bounds<Pixels>],
    quads: &[[f64; 8]],
    color: gpui::Hsla,
) {
    if clips.is_empty() || quads.is_empty() {
        return;
    }
    let Some([x0, y0, x1, y1]) = window_rect(placement, quads) else {
        return;
    };
    let rect = Bounds::from_corners(
        point(px(x0 as f32), px(y0 as f32)),
        point(px(x1 as f32), px(y1 as f32)),
    );
    let matrix = placement.matrix;
    for &bounds in clips {
        if !bounds.intersects(&rect) {
            continue;
        }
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
                    window.paint_path(path, color);
                }
            }
        });
    }
}

/// A quad set's bounding box in window logical pixels.
fn window_rect(placement: Placement, quads: &[[f64; 8]]) -> Option<[f64; 4]> {
    let points: Vec<f64> = super::project(quads, placement.matrix).flatten().collect();
    let xs = points.iter().step_by(2);
    let ys = points.iter().skip(1).step_by(2);
    let (x0, x1) = xs.fold((f64::MAX, f64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
    let (y0, y1) = ys.fold((f64::MAX, f64::MIN), |(a, b), &y| (a.min(y), b.max(y)));
    (x0 <= x1).then_some([x0, y0, x1, y1])
}

/// The vertical centre of `quads` on their page, from 0 at the top to 1,
/// and their bounding box in window coordinates.
fn quads_fraction(placement: Placement, quads: &[[f64; 8]]) -> Option<(f64, [f64; 4])> {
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

fn contains([l, b, r, t]: [f64; 4], [x, y]: [f64; 2]) -> bool {
    x >= l.min(r) && x <= l.max(r) && y >= b.min(t) && y <= b.max(t)
}

fn link_bytes(link: &Link) -> usize {
    size_of::<Link>() + link.id.capacity() + link.target.bytes()
}
