//! The words under the document's highlights, underlines and other text marks, for the annotations
//! list. The file holds only where a mark lies, so its words come from the page's text in the
//! background: from resident pages already in memory and from unread pages some pages at a time.
use super::Viewer;
use crate::{
    application::grant::Grant,
    history::annotations::{Entity, Kind},
    jobs::Stop,
    layout::PageBox,
    pilot_edit::geometry::Rect,
    selection::Inventory,
    selection::copy::{COPY_PORTION_PAGES, ReadError, read_pages},
    shell::catalog::Strings,
    ui::kept::{Kept, Stage},
};
use gpui::{Context, EntityId};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

/// The document, the bytes this view shows, and the edits the marks were taken from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Base {
    pub(super) document: EntityId,
    file: (u64, u64),
    edits: u64,
}

/// One portion of the reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key {
    base: Base,
    portion: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct Mark {
    id: String,
    /// From 1.
    page: usize,
    rects: Vec<Rect>,
}

impl Mark {
    fn of(entity: &Entity) -> Option<Self> {
        if entity.kind != Kind::TextMarkup {
            return None;
        }
        Some(Self {
            id: entity.identity.id.clone(),
            page: entity.page_index as usize + 1,
            rects: serde_json::from_value(entity.fields.get("quadPoints")?.clone()).ok()?,
        })
    }
}

/// The words read under one mark.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Passage {
    pub(super) text: String,
    /// False if the page has text that could not be read, so words may be missing.
    pub(super) complete: bool,
}

impl Passage {
    fn under(mark: &Mark, page: PageBox, text: &Inventory) -> Self {
        Self {
            text: text.words_under(page, &mark.rects),
            complete: !text.incomplete(),
        }
    }
}

#[derive(Clone)]
struct Found {
    mark: Mark,
    base: Base,
    /// `None`: the page could not be read.
    text: Option<Passage>,
}

impl Found {
    /// Whether this still answers for `mark`. A page that could not be read is asked again after an edit.
    fn answers(&self, mark: &Mark, base: &Base) -> bool {
        self.mark == *mark
            && self.base.document == base.document
            && (self.base == *base || (self.text.is_some() && self.base.file == base.file))
    }
}

/// Gaps found while reading marked words across the whole document, so a filtered view or export
/// never treats an unreadable or partly read book as a complete filter result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FilterGaps {
    /// Marks whose page text could not be read (or were skipped after a read error).
    pub(super) unread: usize,
    /// True if any mark's page had partly unreadable text (words may be missing).
    pub(super) partial: bool,
    /// True if the file changed while reading marked text.
    pub(super) file_changed: bool,
}

impl FilterGaps {
    pub(super) fn notes(&self, strings: &Strings) -> Vec<String> {
        let mut notes = Vec::new();
        if self.file_changed {
            notes.push(
                strings
                    .text("annotations.fileChangedWhileReading")
                    .to_owned(),
            );
        } else if self.unread > 0 {
            notes.push(strings.count("annotations.unreadMarks", self.unread));
        }
        if self.partial {
            notes.push(strings.text("annotations.partlyReadMarks").to_owned());
        }
        notes
    }
}

/// The words of each mark by annotation ID. Immutable accepted entries are shared across portions
/// via `Arc` instead of cloning strings and rectangles on the window thread.
#[derive(Default)]
pub(super) struct Words {
    found: HashMap<String, Arc<Found>>,
    /// More pages wait for the next portion.
    more: bool,
    gaps: FilterGaps,
}

pub(super) type MarkedWords = Kept<Key, Words>;

impl Words {
    /// Returns accepted words for `entity` only while they still describe `entity` at `base`.
    /// Otherwise the mark's words are pending (`None`) and never act as stale filter evidence.
    pub(super) fn get_for(&self, entity: &Entity, base: Base) -> Option<&str> {
        let found = self.found.get(&entity.identity.id)?;
        let mark = Mark::of(entity)?;
        if !found.answers(&mark, &base) {
            return None;
        }
        Some(&found.text.as_ref()?.text)
    }

    fn add(&mut self, mark: Mark, base: Base, text: Option<Passage>) {
        self.accept(Arc::new(Found { mark, base, text }));
    }

    fn accept(&mut self, found: Arc<Found>) {
        if let Some(text) = &found.text {
            self.gaps.unread -= 1;
            self.gaps.partial |= !text.complete;
        }
        self.found.insert(found.mark.id.clone(), found);
    }
}

/// The marks to read by page, with the shape of each page.
type Unread = BTreeMap<usize, (PageBox, Vec<Mark>)>;

/// Resident pages whose marks are computed on the same worker without touching disk.
type Resident = BTreeMap<usize, (PageBox, Arc<Inventory>, Vec<Mark>)>;

/// A batch holds one immutable text snapshot per resident page. Only missing pages use the file.
#[derive(Default)]
struct Batch {
    resident: Resident,
    unread: Unread,
}

impl Batch {
    fn queue(&mut self, document: &super::Document, mark: Mark) {
        let Some(page) = document.pages.get(mark.page - 1).copied() else {
            return;
        };
        if let Some(text) = document.text.resident_arc(mark.page) {
            let (_, _, marks) = self
                .resident
                .entry(mark.page)
                .or_insert_with(|| (page, Arc::clone(text), Vec::new()));
            marks.push(mark);
        } else {
            self.unread
                .entry(mark.page)
                .or_insert((page, Vec::new()))
                .1
                .push(mark);
        }
    }

    fn read(
        self,
        grant: Grant,
        revision: String,
        stop: &Stop,
        mut progress: impl FnMut(u32),
        mut accept: impl FnMut(Mark, Option<Passage>),
    ) -> Result<(), ReadError> {
        let mut pages = 0;
        for (page, text, marks) in self.resident.into_values() {
            for mark in marks {
                if stop.stopped() {
                    return Ok(());
                }
                let passage = Passage::under(&mark, page, &text);
                accept(mark, Some(passage));
            }
            pages += 1;
            progress(pages);
        }
        if self.unread.is_empty() || stop.stopped() {
            return Ok(());
        }
        let (read, result) = read_marks(grant, revision, &self.unread, &|| stop.stopped(), || {
            pages += 1;
            progress(pages);
        });
        for (mark, text) in read {
            accept(mark, text);
        }
        result
    }
}

/// The words read under each mark.
type Read = Vec<(Mark, Option<Passage>)>;

/// `page_read` is called after each page. After an error no mark has words.
fn read_marks(
    grant: Grant,
    revision: String,
    unread: &Unread,
    stopped: &dyn Fn() -> bool,
    mut page_read: impl FnMut(),
) -> (Read, Result<(), ReadError>) {
    let pages = unread.keys().copied();
    let read = read_pages(grant, revision, pages, stopped, |page, text| -> Read {
        page_read();
        let (shape, marks) = &unread[&page];
        let under = |mark: &Mark| {
            let text = text.as_ref().ok()?;
            Some(Passage::under(mark, *shape, text))
        };
        marks
            .iter()
            .take_while(|_| !stopped())
            .map(|mark| (mark.clone(), under(mark)))
            .collect()
    });
    match read {
        Ok(pages) => (pages.into_iter().flatten().collect(), Ok(())),
        Err(error) => {
            let marks = unread.values().flat_map(|(_, marks)| marks);
            (marks.map(|mark| (mark.clone(), None)).collect(), Err(error))
        }
    }
}

/// The words of a fixed set of marks, for a job that needs all of them.
#[derive(Default)]
pub(super) struct AllWords {
    /// By annotation ID. `None`: the page could not be read.
    pub(super) found: HashMap<String, Option<Passage>>,
    /// The file was no longer the open one, so nothing that was read from it is in `found`.
    pub(super) file_changed: bool,
    batch: Batch,
}

impl AllWords {
    pub(super) fn pages_to_read(&self) -> u32 {
        (self.batch.resident.len() + self.batch.unread.len()) as u32
    }

    /// The marks whose words are here or still to read.
    pub(super) fn marks(&self) -> usize {
        let resident = self
            .batch
            .resident
            .values()
            .map(|(_, _, marks)| marks.len());
        let unread = self.batch.unread.values().map(|(_, marks)| marks.len());
        self.found.len() + resident.sum::<usize>() + unread.sum::<usize>()
    }

    /// Reads the words that are missing. `progress` gets the number of pages read.
    pub(super) fn read(
        &mut self,
        grant: Grant,
        revision: String,
        stop: &Stop,
        progress: &dyn Fn(u32),
    ) {
        let result =
            std::mem::take(&mut self.batch).read(grant, revision, stop, progress, |mark, text| {
                self.found.insert(mark.id, text);
            });
        self.file_changed = matches!(result, Err(ReadError::Changed(_)));
        if let Err(error) = result
            && !stop.stopped()
        {
            crate::app_log::error(&format!("marked words could not be read: {error}"));
        }
    }
}

impl Viewer {
    pub(super) fn marked_words_base(&self) -> Option<Base> {
        let document = self.shared()?.entity_id();
        let doc = self.document.as_ref()?;
        let edits = doc.edits.as_ref()?;
        Some(Base {
            document,
            file: (doc.id, self.shown_generation()),
            edits: edits.generation(),
        })
    }

    /// Whether a marked-words read is still in flight or pending for the current document and edit
    /// revision. Returns false once all portions finished or stopped on an error.
    pub(super) fn marked_words_reading(&self) -> bool {
        let Some(base) = self.marked_words_base() else {
            return false;
        };
        self.tab.sidebar.as_ref().is_some_and(|sidebar| {
            sidebar
                .marked_words
                .shown_entry()
                .is_none_or(|(key, words)| key.base != base || words.more)
        })
    }

    pub(super) fn marked_words_filter_gaps(&self) -> FilterGaps {
        self.tab
            .sidebar
            .as_ref()
            .and_then(|sidebar| sidebar.marked_words.shown_entry())
            .filter(|(key, words)| Some(key.base) == self.marked_words_base() && !words.more)
            .map_or(FilterGaps::default(), |(_, words)| words.gaps)
    }

    /// The words of a single text mark for synchronous one-item UI actions (context-menu copy and
    /// single-annotation summary), reusing accepted words when valid or reading the resident page.
    pub(super) fn word_of(&self, entity: &Entity) -> Option<Passage> {
        let base = self.marked_words_base()?;
        let document = self.document.as_ref()?;
        let mark = Mark::of(entity)?;
        if let Some(found) = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|sidebar| sidebar.marked_words.shown())
            .and_then(|known| known.found.get(&mark.id))
            .filter(|old| old.answers(&mark, &base))
            && let Some(text) = &found.text
        {
            return Some(text.clone());
        }
        let page = document.pages.get(mark.page - 1).copied()?;
        let text = document.text.resident(mark.page)?;
        Some(Passage::under(&mark, page, text))
    }

    /// The words of the text marks among `ids`: those already found, and what is still to read
    /// off the window thread (both resident pages via `Arc<Inventory>` and unread disk pages).
    pub(super) fn words_of(&self, ids: &HashSet<&str>) -> AllWords {
        let mut all = AllWords::default();
        let Some(base) = self.marked_words_base() else {
            return all;
        };
        let Some(document) = self.document.as_ref() else {
            return all;
        };
        let Some(edits) = document.edits.as_ref() else {
            return all;
        };
        let sidebar = self.tab.sidebar.as_ref();
        let known = sidebar.and_then(|sidebar| sidebar.marked_words.shown());
        let wanted = edits
            .live()
            .filter(|entity| ids.contains(entity.identity.id.as_str()));
        for mark in wanted.filter_map(Mark::of) {
            let old = known
                .and_then(|known| known.found.get(&mark.id))
                .filter(|old| old.answers(&mark, &base))
                .and_then(|old| old.text.clone());
            if old.is_some() {
                all.found.insert(mark.id, old);
                continue;
            }
            all.batch.queue(document, mark);
        }
        all
    }

    /// Brings the words up to date with the marks. Only new and changed marks are read; unchanged
    /// marks share their accepted `Arc<Found>` entries across portions without flickering, while
    /// changed marks are pending until the worker answers for the current revision.
    pub(super) fn read_marked_words(&mut self, cx: &mut Context<Self>) {
        // The marks may already name pages that the view has not read yet.
        if self.reopening() {
            return;
        }
        let Some(base) = self.marked_words_base() else {
            return;
        };
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let Some(edits) = document.edits.as_ref() else {
            return;
        };
        let Some(sidebar) = self.tab.sidebar.as_mut() else {
            return;
        };
        let kept = &mut sidebar.marked_words;
        if kept.wanted_key().is_some_and(|key| key.base == base) {
            return;
        }
        if kept
            .shown_key()
            .is_some_and(|key| key.base.document != base.document)
        {
            kept.forget();
        }
        let mut portion = 0;
        if let Some((shown, words)) = kept.shown_entry()
            && shown.base == base
        {
            if !words.more {
                return;
            }
            portion = shown.portion + 1;
        }
        let key = Key { base, portion };
        let known = kept.shown();
        let mut words = Words::default();
        let mut batch = Batch::default();
        for mark in edits.live().filter_map(Mark::of) {
            words.gaps.unread += 1;
            if let Some(old) = known
                .and_then(|known| known.found.get(&mark.id))
                .filter(|old| old.answers(&mark, &base))
            {
                words.accept(Arc::clone(old));
                continue;
            }
            batch.queue(document, mark);
        }
        if let Some(next) = batch.unread.keys().nth(COPY_PORTION_PAGES).copied() {
            batch.unread.split_off(&next);
            words.more = true;
        }
        if batch.resident.is_empty() && batch.unread.is_empty() {
            kept.set_ready(key, words);
            return;
        }
        let (grant, revision) = (document.grant.clone(), document.revision.to_string());
        let stop = Stop::default();
        let cancel = stop.clone();
        kept.load_staged(
            key,
            None,
            Some(Box::new(move || cancel.stop())),
            cx,
            |viewer: &mut Viewer| {
                let sidebar = viewer.tab.sidebar.as_mut()?;
                Some(&mut sidebar.marked_words)
            },
            move |_, _, _| Stage::Read((words, batch)),
            move |(mut words, batch)| {
                let result = batch.read(
                    grant,
                    revision,
                    &stop,
                    |_| {},
                    |mark, text| words.add(mark, base, text),
                );
                if result.is_err() {
                    words.more = false;
                    if matches!(result, Err(ReadError::Changed(_))) {
                        words.gaps.file_changed = true;
                    }
                }
                (words, result, stop.stopped())
            },
            |viewer, key, (words, result, cancelled), _| {
                if cancelled || viewer.marked_words_base() != Some(key.base) {
                    return None;
                }
                if let Err(error) = result {
                    crate::app_log::error(&format!("marked words could not be read: {error}"));
                }
                Some(words)
            },
        );
    }
}
