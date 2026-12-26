//! The document's structure metadata (M18, section 9.2): printed page labels, bookmarks and the
//! opening page, kept as one snapshot per change as `useWorkspaceMetadataHistory.ts` keeps them.
//!
//! Each part is what the engine's `readCatalog` reported for the bytes, or `None` when that part could
//! not be read. An unreadable part is never written. Each bookmark carries a local identity through edits.
//! A save resolves it against the working snapshot and sends only source positions.
//!
//! Like the annotations, the store keeps three states: `current` (what the views show), `working`
//! (what the working bytes hold) and `saved` (what the destination holds). A Save writes the parts
//! where `current` differs from `working`; the document is unsaved while `current` differs from `saved`.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{borrow::Cow, collections::BTreeMap, sync::Arc};

/// The pinned native bookmark mutation admission limit (levels, root = 1).
pub(crate) const MAX_BOOKMARK_DEPTH: usize = 64;

pub(crate) fn bookmark_depth(items: &[Value]) -> usize {
    let mut peak = 0;
    let mut pending = vec![(items, 1_usize)];
    while let Some((items, level)) = pending.pop() {
        if items.is_empty() {
            continue;
        }
        peak = peak.max(level);
        for item in items {
            if let Some(children) = item["items"].as_array() {
                pending.push((children.as_slice(), level + 1));
            }
        }
    }
    peak
}

/// One `/PageLabels` range: from one-based `start_page` on, `prefix` and numbers from `start_number` in
/// `style` (`D`, `R`, `r`, `A`, `a`, or none for the prefix alone).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelRange {
    pub start_page: u32,
    pub style: Option<String>,
    pub prefix: String,
    pub start_number: u64,
}

impl LabelRange {
    fn implicit() -> Self {
        Self {
            start_page: 1,
            style: Some("D".into()),
            prefix: String::new(),
            start_number: 1,
        }
    }
}

/// The highest number a new numbering in `style` starts from.
pub fn max_start_number(style: Option<&str>) -> u64 {
    match style {
        Some("A" | "a") => 26 * 4,
        Some("R" | "r") => 3999,
        _ => 4_294_967_295,
    }
}

/// `admitPdfPageLabelStartNumber`: a new numbering start within the style's range.
pub fn admit_start_number(style: Option<&str>, start: u64) -> u64 {
    start.clamp(1, max_start_number(style))
}

fn style_of(style: Option<&str>) -> Option<String> {
    match style {
        None => None,
        Some(style @ ("R" | "r" | "A" | "a")) => Some(style.to_owned()),
        Some(_) => Some("D".to_owned()),
    }
}

/// `normalizePageLabelRanges`: ranges inside the document, one per start page (the last wins), page 1
/// always covered, and a range that only continues the one before it dropped.
pub fn normalize(ranges: &[LabelRange], total: u32) -> Vec<LabelRange> {
    canonical(ranges, total).into_owned()
}

fn continues(previous: &LabelRange, range: &LabelRange) -> bool {
    previous.style == range.style
        && previous.prefix == range.prefix
        && (range.style.is_none()
            || previous
                .start_number
                .checked_add(u64::from(range.start_page - previous.start_page))
                == Some(range.start_number))
}

/// History normally holds canonical ranges already. Borrow them for the view,
/// but still accept unordered or duplicate starts from a recovered draft.
pub(crate) fn canonical(ranges: &[LabelRange], total: u32) -> Cow<'_, [LabelRange]> {
    if total == 0 {
        return Cow::Borrowed(&[]);
    }
    if ranges.first().is_some_and(|r| r.start_page == 1)
        && ranges.last().is_some_and(|r| r.start_page <= total)
        && ranges
            .windows(2)
            .all(|w| w[0].start_page < w[1].start_page && !continues(&w[0], &w[1]))
        && ranges.iter().all(|r| {
            r.start_number > 0
                && matches!(r.style.as_deref(), None | Some("D" | "r" | "R" | "a" | "A"))
        })
    {
        return Cow::Borrowed(ranges);
    }
    let implicit = LabelRange::implicit();
    let mut starts = BTreeMap::from([(1, &implicit)]);
    for range in ranges {
        if (1..=total).contains(&range.start_page) {
            starts.insert(range.start_page, range);
        }
    }
    let mut canonical: Vec<LabelRange> = Vec::with_capacity(starts.len());
    for range in starts.into_values() {
        let range = LabelRange {
            style: style_of(range.style.as_deref()),
            start_number: range.start_number.max(1),
            ..range.clone()
        };
        if !canonical.last().is_some_and(|prev| continues(prev, &range)) {
            canonical.push(range);
        }
    }
    Cow::Owned(canonical)
}

/// `replacePageLabelRange`: pages `first..=last` (one-based) take `replacement`'s numbering from
/// `replacement.start_number`, and the page after them keeps the numbering it had.
pub fn replace(
    total: u32,
    ranges: &[LabelRange],
    first: u32,
    last: u32,
    replacement: &LabelRange,
) -> Vec<LabelRange> {
    let current = normalize(ranges, total);
    if total == 0 {
        return current;
    }
    let (first, last) = (first.clamp(1, total), last.clamp(1, total));
    let (first, last) = (first.min(last), first.max(last));
    // The old numbering of the page after the span, carried on there.
    let after = (last < total).then(|| {
        let owner = current
            .iter()
            .rev()
            .find(|range| range.start_page <= last + 1)
            .cloned()
            .unwrap_or_else(LabelRange::implicit);
        continued(&owner, last + 1)
    });
    let style = style_of(replacement.style.as_deref());
    let mut next: Vec<LabelRange> = current
        .into_iter()
        .filter(|range| range.start_page < first || range.start_page > last + 1)
        .collect();
    next.push(LabelRange {
        start_page: first,
        start_number: admit_start_number(style.as_deref(), replacement.start_number.max(1)),
        style,
        prefix: replacement.prefix.clone(),
    });
    next.extend(after);
    normalize(&next, total)
}

/// `continuePageLabelRange`: `range`'s numbering carried on from `page`, a page it covers.
fn continued(range: &LabelRange, page: u32) -> LabelRange {
    LabelRange {
        start_page: page,
        start_number: if range.style.is_none() {
            range.start_number
        } else {
            range.start_number + u64::from(page - range.start_page)
        },
        ..range.clone()
    }
}

/// The catalog's ranges (zero-based `pageIndex`, `style`, `prefix`, `start`) as normalized ranges.
fn labels_from_catalog(value: &Value, total: u32) -> Option<Vec<LabelRange>> {
    let ranges = value.as_array()?;
    let ranges: Vec<LabelRange> = ranges
        .iter()
        .filter_map(|range| {
            Some(LabelRange {
                start_page: u32::try_from(range["pageIndex"].as_u64()?.checked_add(1)?).ok()?,
                style: range["style"].as_str().map(str::to_owned),
                prefix: range["prefix"].as_str().unwrap_or_default().to_owned(),
                start_number: range["start"].as_u64().unwrap_or(1),
            })
        })
        .collect();
    Some(normalize(&ranges, total))
}

/// The opening page, zero-based, `None` for the PDF default (page 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening(pub Option<u32>);

/// `Eq` lets two `Arc`s of the same state compare by pointer: every tab asks on each frame whether it is
/// unsaved, and a bookmark tree can be large.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Metadata {
    pub labels: Option<Vec<LabelRange>>,
    pub bookmarks: Option<Vec<Value>>,
    pub opening: Option<Opening>,
}

// The editor clones and moves whole entries. New entries have no source identity.
// An indirect source root and its ordinal stay valid through deletion and Undo.
// Older catalog reports supply no root, so remap their tokens against the working tree.
const OUTLINE_ID: &str = "_outlineId";

fn visit_bookmarks(items: &mut [Value], visit: &mut impl FnMut(&mut Map<String, Value>)) {
    for item in items {
        if let Some(entry) = item.as_object_mut() {
            visit(entry);
            if let Some(children) = entry.get_mut("items").and_then(Value::as_array_mut) {
                visit_bookmarks(children, visit);
            }
        }
    }
}

fn bookmark_mutation(items: &[Value], working: &[Value], total: u32, untitled: &str) -> Value {
    fn index(items: &[Value], next: &mut usize, positions: &mut BTreeMap<u64, usize>) {
        for item in items {
            if let Some(id) = item[OUTLINE_ID].as_u64() {
                positions.insert(id, *next);
            }
            *next += 1;
            if let Some(children) = item["items"].as_array() {
                index(children, next, positions);
            }
        }
    }
    let mut positions = BTreeMap::new();
    index(working, &mut 0, &mut positions);
    let mut items = items.to_vec();
    let mut indices = Vec::new();
    let mut root = None;
    visit_bookmarks(&mut items, &mut |entry| {
        let source = entry.remove(OUTLINE_ID);
        let index = match source {
            Some(Value::Array(pair)) if pair.len() == 2 => {
                root.get_or_insert_with(|| pair[0].clone());
                pair[1].as_u64().map(|i| i as usize)
            }
            Some(id) => id.as_u64().and_then(|id| positions.remove(&id)),
            None => None,
        };
        indices.push(index);
    });
    json!({"totalPages":total, "untitledLabel":untitled, "items":items, "source":{"indices":indices, "root":root}})
}

impl Metadata {
    /// What the engine's `readCatalog` report holds for a `total`-page document.
    pub fn from_catalog(catalog: &Value, total: u32) -> Self {
        let opening = match &catalog["openingPageIndexError"] {
            Value::String(_) => None,
            _ => match catalog["openingPageIndex"].as_u64() {
                Some(index) if index < u64::from(total) => {
                    Some(Opening((index > 0).then_some(index as u32)))
                }
                _ => Some(Opening(None)),
            },
        };
        Self {
            labels: labels_from_catalog(&catalog["pageLabels"], total),
            bookmarks: catalog["bookmarks"].as_array().cloned().map(|mut items| {
                let mut next = 0_u64;
                visit_bookmarks(&mut items, &mut |entry| {
                    let identity = match catalog.get("bookmarkRoot") {
                        Some(root) => json!([root, next]),
                        None => next.into(),
                    };
                    entry.insert(OUTLINE_ID.into(), identity);
                    next += 1;
                });
                items
            }),
            opening,
        }
    }

    /// The `saveMutations` parts that change `from` into `self`, for a `total`-page document.
    pub fn mutations(&self, from: &Self, total: u32, untitled: &str) -> Map<String, Value> {
        let mut out = Map::new();
        if let Some(labels) = &self.labels
            && from.labels.as_ref() != Some(labels)
        {
            out.insert(
                "pageLabels".into(),
                json!({"totalPages": total, "ranges": labels}),
            );
        }
        if let Some(bookmarks) = &self.bookmarks
            && from.bookmarks.as_ref() != Some(bookmarks)
        {
            out.insert(
                "bookmarks".into(),
                bookmark_mutation(
                    bookmarks,
                    from.bookmarks.as_deref().unwrap_or_default(),
                    total,
                    untitled,
                ),
            );
        }
        if let Some(Opening(page)) = self.opening
            && from.opening != self.opening
        {
            out.insert(
                "openingPage".into(),
                json!({"totalPages": total, "pageIndex": page}),
            );
        }
        out
    }

    /// A rough declared cost for the ledger's budget, as `estimateSnapshotBytes` charges it.
    fn bytes(&self) -> u64 {
        let labels = self.labels.as_ref().map_or(0, |labels| {
            labels
                .iter()
                .map(|range| 64 + range.prefix.len() as u64)
                .sum()
        });
        let bookmarks = self.bookmarks.as_ref().map_or(0, |items| {
            serde_json::to_string(items).map_or(0, |s| s.len() as u64)
        });
        labels + bookmarks
    }
}

/// One metadata change: the snapshot before and after, as Electron's metadata command holds them.
#[derive(Clone, Debug)]
pub struct MetadataCommand {
    pub before: Arc<Metadata>,
    pub after: Arc<Metadata>,
}

impl MetadataCommand {
    pub fn bytes(&self) -> u64 {
        self.before.bytes() + self.after.bytes()
    }
}

/// The live and working metadata of one side of a file entry; the saved file's is the document's.
#[derive(Clone, Debug, Default)]
pub struct MetadataSide {
    current: Arc<Metadata>,
    working: Arc<Metadata>,
}

/// Parts a crash left unsaved, applied over the first read of the bytes that holds them (Electron's
/// `restoreRecovery`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recovered {
    pub labels: Option<Vec<LabelRange>>,
    pub bookmarks: Option<Vec<Value>>,
    pub opening: Option<Opening>,
}

impl Recovered {
    pub fn is_empty(&self) -> bool {
        self.labels.is_none() && self.bookmarks.is_none() && self.opening.is_none()
    }
}

#[derive(Clone, Debug, Default)]
pub struct MetadataStore {
    current: Arc<Metadata>,
    working: Arc<Metadata>,
    saved: Arc<Metadata>,
    /// Recovered parts no read of the bytes held yet: before the first one, or because the part could
    /// not be read. They stay unsaved until then.
    recovered: Option<Recovered>,
}

impl MetadataStore {
    pub fn current(&self) -> &Metadata {
        &self.current
    }

    /// Takes a read of the bytes; with `preserve_saved_baseline` only the working bytes hold it.
    /// Parts a crash left unsaved go over it, still unsaved, and no history entry records them.
    pub fn read(&mut self, read: Metadata, preserve_saved_baseline: bool) {
        let read = Arc::new(read);
        self.working = read.clone();
        if !preserve_saved_baseline {
            self.saved = read.clone();
        }
        self.current = match self.recovered.take() {
            Some(mut parts) => {
                // A part the bytes could not read stays unreadable and is never written; what was
                // recovered of it waits for a read that holds it.
                fn over<T>(read: &mut Option<T>, part: &mut Option<T>) {
                    if read.is_some() && part.is_some() {
                        *read = part.take();
                    }
                }
                let mut current = (*read).clone();
                over(&mut current.labels, &mut parts.labels);
                over(&mut current.bookmarks, &mut parts.bookmarks);
                over(&mut current.opening, &mut parts.opening);
                self.recover(parts);
                Arc::new(current)
            }
            None => read,
        };
    }

    /// Keeps parts recovered after a crash for the first read of the bytes that holds them.
    pub fn recover(&mut self, parts: Recovered) {
        self.recovered = (!parts.is_empty()).then_some(parts);
    }

    /// The recovered parts no read held yet.
    pub fn waiting(&self) -> Option<&Recovered> {
        self.recovered.as_ref()
    }

    /// The parts the crash drafts must keep: those the working bytes, which the drafts go over, do not
    /// hold (`captureRecovery`), and the recovered ones no read held yet. A part only the saved file
    /// lacks is in those bytes, and a draft that repeats it could later replace a newer one.
    pub fn unsaved(&self) -> Recovered {
        let (current, working) = (&self.current, &self.working);
        let waiting = self.recovered.clone().unwrap_or_default();
        Recovered {
            labels: waiting.labels.or_else(|| {
                (current.labels != working.labels)
                    .then(|| current.labels.clone())
                    .flatten()
            }),
            bookmarks: waiting.bookmarks.or_else(|| {
                (current.bookmarks != working.bookmarks)
                    .then(|| current.bookmarks.clone())
                    .flatten()
            }),
            opening: waiting.opening.or_else(|| {
                (current.opening != working.opening)
                    .then_some(current.opening)
                    .flatten()
            }),
        }
    }

    /// A changed bookmark tree must be writable by the native engine.
    /// A deeper existing tree may stay untouched or be reduced. Do not
    /// reintroduce an unsaveable tree during or after a reduction Save.
    pub(crate) fn bookmark_target_allowed(&self, next: &Metadata) -> bool {
        next.bookmarks == self.current.bookmarks
            || next.bookmarks.as_deref().map_or(0, bookmark_depth) <= MAX_BOOKMARK_DEPTH
    }

    /// Makes `next` current; `None` when nothing changes or the target cannot be published.
    pub fn set(&mut self, next: Metadata) -> Option<MetadataCommand> {
        if *self.current == next || !self.bookmark_target_allowed(&next) {
            return None;
        }
        let after = Arc::new(next);
        let before = std::mem::replace(&mut self.current, after.clone());
        Some(MetadataCommand { before, after })
    }

    pub fn replay(&mut self, command: &MetadataCommand, undo: bool) {
        self.current = if undo {
            command.before.clone()
        } else {
            command.after.clone()
        };
    }

    /// Whether the document has what the destination lacks. Recovered parts count until a read holds
    /// them, or a document closed before that would lose them without a question.
    pub fn dirty(&self) -> bool {
        self.recovered.is_some() || self.current != self.saved
    }

    /// Whether recovered parts no read held yet are all the destination lacks.
    pub fn only_waits(&self) -> bool {
        self.recovered.is_some() && self.current == self.saved
    }

    pub fn labels_dirty(&self) -> bool {
        self.current.labels != self.saved.labels
    }

    pub fn bookmarks_dirty(&self) -> bool {
        self.current.bookmarks != self.saved.bookmarks
    }

    pub fn opening_dirty(&self) -> bool {
        self.current.opening != self.saved.opening
    }

    /// What a write must add to the working bytes.
    pub fn pending(&self, total: u32, untitled: &str) -> Map<String, Value> {
        self.current.mutations(&self.working, total, untitled)
    }

    /// The state a Save freezes.
    pub fn frozen(&self) -> Arc<Metadata> {
        self.current.clone()
    }

    /// A Save wrote `frozen` into the working bytes, and published them unless `working_only`.
    pub fn settle(&mut self, frozen: Arc<Metadata>, working_only: bool) {
        self.working = frozen.clone();
        if !working_only {
            self.saved = frozen;
        }
    }

    /// A page operation's result: its read becomes current and working; returns the side before.
    pub fn take_pages(&mut self, read: Metadata) -> MetadataSide {
        let read = Arc::new(read);
        MetadataSide {
            current: std::mem::replace(&mut self.current, read.clone()),
            working: std::mem::replace(&mut self.working, read),
        }
    }

    /// A copy of the live state: the side before new bytes that keep it.
    pub fn side(&self) -> MetadataSide {
        MetadataSide {
            current: self.current.clone(),
            working: self.working.clone(),
        }
    }

    pub fn exchange(&mut self, side: &mut MetadataSide) {
        std::mem::swap(&mut self.current, &mut side.current);
        std::mem::swap(&mut self.working, &mut side.working);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start_page: u32, style: Option<&str>, prefix: &str, start_number: u64) -> LabelRange {
        LabelRange {
            start_page,
            style: style.map(str::to_owned),
            prefix: prefix.into(),
            start_number,
        }
    }

    #[test]
    fn normalization_covers_page_one_and_drops_continuations() {
        assert_eq!(normalize(&[], 5), [range(1, Some("D"), "", 1)]);
        assert_eq!(
            normalize(
                &[
                    range(1, Some("r"), "", 1),
                    range(3, Some("r"), "", 3),
                    range(4, Some("D"), "", 1),
                    range(9, Some("D"), "", 1),
                    range(0, Some("D"), "", 1),
                ],
                6
            ),
            [range(1, Some("r"), "", 1), range(4, Some("D"), "", 1)]
        );
        // Prefix-only ranges continue whatever their numbers.
        assert_eq!(
            normalize(&[range(1, None, "Plate", 1), range(2, None, "Plate", 7)], 3),
            [range(1, None, "Plate", 1)]
        );
    }

    #[test]
    fn a_replaced_span_keeps_the_numbering_after_it() {
        // Front matter i-iv, body 1-6 from page 5.
        let book = [range(1, Some("r"), "", 1), range(5, Some("D"), "", 1)];
        // Pages 3-6 become A-1, A-2, ...; page 7 keeps its old label "3".
        assert_eq!(
            replace(10, &book, 3, 6, &range(0, Some("D"), "A-", 1)),
            [
                range(1, Some("r"), "", 1),
                range(3, Some("D"), "A-", 1),
                range(7, Some("D"), "", 3),
            ]
        );
        // The whole document, start beyond a roman's limit admitted to 3999.
        assert_eq!(
            replace(4, &book, 1, 4, &range(0, Some("R"), "", 5000)),
            [range(1, Some("R"), "", 3999)]
        );
        // E141: a prefix on every page keeps the decimal numbers.
        assert_eq!(
            replace(2, &[], 1, 2, &range(0, Some("D"), "A104-", 1)),
            [range(1, Some("D"), "A104-", 1)]
        );
    }

    #[test]
    fn outline_identity_tracks_moves_inserts_and_a_second_save() {
        let read = Metadata::from_catalog(
            &json!({"bookmarks":[
                {"title":"Part","items":[{"title":"Introduction","items":[]}]},
                {"title":"Part","items":[]}
            ]}),
            2,
        );
        let mut edited = read.clone();
        let items = edited.bookmarks.as_mut().unwrap();
        items.swap(0, 1);
        items[1]["title"] = "Part I".into();
        items.insert(0, json!({"title":"Part","items":[]}));
        let first = edited.mutations(&read, 2, "Untitled");
        assert_eq!(
            first["bookmarks"]["source"]["indices"],
            json!([null, 2, 0, 1])
        );
        assert!(!first["bookmarks"]["items"].to_string().contains(OUTLINE_ID));
        let mut next = edited.clone();
        next.bookmarks.as_mut().unwrap().remove(1);
        let second = next.mutations(&edited, 2, "Untitled");
        assert_eq!(
            second["bookmarks"]["source"]["indices"],
            json!([null, 2, 3])
        );
    }

    #[test]
    fn the_catalog_read_and_the_mutations() {
        let catalog = json!({
            "pageLabels": [{"pageIndex": 0, "style": "r", "start": 1}, {"pageIndex": 2, "style": "D"}],
            "bookmarks": [{"title": "One", "pageIndex": 0, "items": []}],
            "openingPageIndex": 2,
        });
        let read = Metadata::from_catalog(&catalog, 4);
        assert_eq!(
            read.labels.as_deref(),
            Some(&[range(1, Some("r"), "", 1), range(3, Some("D"), "", 1)][..])
        );
        assert_eq!(read.opening, Some(Opening(Some(2))));
        assert!(read.mutations(&read, 4, "Untitled").is_empty());
        let mut edited = read.clone();
        edited.opening = Some(Opening(None));
        let mutations = edited.mutations(&read, 4, "Untitled");
        assert_eq!(mutations.keys().collect::<Vec<_>>(), ["openingPage"]);
        assert_eq!(mutations["openingPage"]["pageIndex"], Value::Null);
        // An unreadable part is never written.
        let unreadable = Metadata::from_catalog(&json!({"pageLabelsError": "bad"}), 4);
        assert!(unreadable.labels.is_none() && unreadable.bookmarks.is_none());
        assert!(
            Metadata {
                opening: None,
                ..unreadable.clone()
            }
            .mutations(&read, 4, "Untitled")
            .is_empty()
        );
    }

    #[test]
    fn shared_states_compare_by_pointer() {
        // `Arc` skips the comparison of its contents only for a type that is `Eq`.
        fn compares_by_pointer<T: Eq>(_: &std::sync::Arc<T>) {}
        let store = MetadataStore::default();
        compares_by_pointer(&store.current);
        assert!(!store.dirty());
    }

    #[test]
    fn recovered_parts_are_unsaved_from_the_start_until_a_read_holds_them() {
        let opening = Some(Opening(Some(2)));
        for (read, unsaved) in [(Some(Opening(None)), true), (opening, false)] {
            let mut store = MetadataStore::default();
            store.recover(Recovered::default());
            assert!(!store.dirty(), "nothing was recovered");
            store.recover(Recovered {
                opening,
                ..Recovered::default()
            });
            assert!(store.dirty());
            store.read(
                Metadata {
                    opening: read,
                    ..Metadata::default()
                },
                false,
            );
            assert_eq!(store.dirty(), unsaved);
        }
    }

    #[test]
    fn a_recovered_part_waits_for_a_read_that_holds_it() {
        let recovered = Recovered {
            labels: Some(vec![range(1, Some("r"), "", 1)]),
            bookmarks: Some(vec![json!({"title": "Recovered", "items": []})]),
            opening: Some(Opening(Some(2))),
        };
        let mut store = MetadataStore::default();
        store.recover(recovered.clone());
        // Nothing could be read: nothing is shown, written or forgotten.
        store.read(Metadata::default(), false);
        assert_eq!(*store.current(), Metadata::default());
        assert!(store.dirty() && store.pending(4, "U").is_empty());
        assert_eq!(store.unsaved(), recovered);
        // One part can be read now. The two others wait, also after a Save.
        let read = Metadata {
            opening: Some(Opening(None)),
            ..Metadata::default()
        };
        store.read(read, false);
        assert_eq!(store.current().opening, recovered.opening);
        assert_eq!(store.unsaved(), recovered);
        store.settle(store.frozen(), false);
        assert!(store.dirty() && store.current().bookmarks.is_none());
        let waiting = Recovered {
            opening: None,
            ..recovered.clone()
        };
        assert_eq!(store.unsaved(), waiting);
        assert_eq!(store.waiting(), Some(&waiting));
        store.read(
            Metadata {
                labels: Some(normalize(&[], 4)),
                bookmarks: Some(Vec::new()),
                opening: recovered.opening,
            },
            false,
        );
        assert_eq!(store.waiting(), None);
        assert_eq!(store.current().bookmarks, recovered.bookmarks);
        assert_eq!(store.unsaved(), waiting);
    }

    #[test]
    fn the_store_tracks_working_and_saved_and_swaps_page_sides() {
        let mut store = MetadataStore::default();
        store.read(Metadata::default(), false);
        let edited = Metadata {
            opening: Some(Opening(Some(1))),
            ..Metadata::default()
        };
        let command = store.set(edited.clone()).unwrap();
        assert!(store.dirty() && !store.pending(3, "U").is_empty());
        store.replay(&command, true);
        assert!(!store.dirty());
        store.replay(&command, false);
        let frozen = store.frozen();
        store.settle(frozen, true);
        assert!(
            store.dirty() && store.pending(3, "U").is_empty(),
            "working only"
        );
        let mut side = store.take_pages(Metadata::default());
        assert_eq!(*store.current(), Metadata::default());
        store.exchange(&mut side);
        assert_eq!(*store.current(), edited);
    }
}
