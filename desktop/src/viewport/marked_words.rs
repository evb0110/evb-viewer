//! The words under the document's highlights, underlines and other text marks, for the annotations
//! list. The file holds only where a mark lies, so its words come from the page's text: from the page
//! on the screen at once, from the other pages in the background, some pages at a time.
use super::Viewer;
use crate::{
    application::grant::Grant,
    history::annotations::{Entity, Kind},
    jobs::Stop,
    layout::PageBox,
    pilot_edit::geometry::Rect,
    selection::Inventory,
    selection::copy::{COPY_PORTION_PAGES, ReadError, read_pages},
    ui::kept::{Kept, Stage},
};
use gpui::{Context, EntityId};
use std::collections::{BTreeMap, HashMap, HashSet};

/// The document, the bytes this view shows, and the edits the marks were taken from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Base {
    document: EntityId,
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
            && (self.base == *base || (self.text.is_some() && self.base.file == base.file))
    }
}

/// The words of each mark by annotation ID.
#[derive(Default)]
pub(super) struct Words {
    found: HashMap<String, Found>,
    /// More pages wait for the next portion.
    more: bool,
}

pub(super) type MarkedWords = Kept<Key, Words>;

impl Words {
    pub(super) fn get(&self, id: &str) -> Option<&str> {
        Some(&self.found.get(id)?.text.as_ref()?.text)
    }

    fn add(&mut self, mark: Mark, base: Base, text: Option<Passage>) {
        self.found
            .insert(mark.id.clone(), Found { mark, base, text });
    }
}

/// The marks to read by page, with the shape of each page.
type Unread = BTreeMap<usize, (PageBox, Vec<Mark>)>;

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
    unread: Unread,
}

impl AllWords {
    pub(super) fn pages_to_read(&self) -> u32 {
        self.unread.len() as u32
    }

    /// The marks whose words are here or still to read.
    pub(super) fn marks(&self) -> usize {
        let unread = self.unread.values().map(|(_, marks)| marks.len());
        self.found.len() + unread.sum::<usize>()
    }

    /// Reads the words that are missing. `progress` gets the number of pages read.
    pub(super) fn read(
        &mut self,
        grant: Grant,
        revision: String,
        stop: &Stop,
        progress: &dyn Fn(u32),
    ) {
        let unread = std::mem::take(&mut self.unread);
        if unread.is_empty() {
            return;
        }
        let mut pages = 0;
        let stopped = || stop.stopped();
        let (read, result) = read_marks(grant, revision, &unread, &stopped, || {
            pages += 1;
            progress(pages);
        });
        self.found
            .extend(read.into_iter().map(|(mark, text)| (mark.id, text)));
        self.file_changed = matches!(result, Err(ReadError::Changed(_)));
        if let Err(error) = result
            && !stop.stopped()
        {
            crate::app_log::error(&format!("marked words could not be read: {error}"));
        }
    }
}

impl Viewer {
    /// The words of the text marks among `ids`: those already found, and what is still to read.
    pub(super) fn words_of(&self, ids: &HashSet<&str>) -> AllWords {
        let mut all = AllWords::default();
        let generation = self.shown_generation();
        let (Some(shared), Some(document)) = (self.shared(), self.document.as_ref()) else {
            return all;
        };
        let Some(edits) = document.edits.as_ref() else {
            return all;
        };
        let base = Base {
            document: shared.entity_id(),
            file: (document.id, generation),
            edits: edits.generation(),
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
            let Some(page) = document.pages.get(mark.page - 1).copied() else {
                continue;
            };
            if let Some(text) = document.text.resident(mark.page) {
                let text = Passage::under(&mark, page, text);
                all.found.insert(mark.id, Some(text));
            } else {
                let (_, marks) = all.unread.entry(mark.page).or_insert((page, Vec::new()));
                marks.push(mark);
            }
        }
        all
    }

    /// Brings the words up to date with the marks. Only new and changed marks are read, and the words
    /// already found stay until their replacement is here.
    pub(super) fn read_marked_words(&mut self, cx: &mut Context<Self>) {
        // The marks may already name pages that the view has not read yet.
        if self.reopening() {
            return;
        }
        let Some(shared) = self.shared().map(gpui::Entity::entity_id) else {
            return;
        };
        let generation = self.shown_generation();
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
        let base = Base {
            document: shared,
            file: (document.id, generation),
            edits: edits.generation(),
        };
        if kept.wanted_key().is_some_and(|key| key.base == base) {
            return;
        }
        if kept
            .shown_key()
            .is_some_and(|key| key.base.document != shared)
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
        let mut unread = Unread::new();
        for mark in edits.live().filter_map(Mark::of) {
            let Some(page) = document.pages.get(mark.page - 1).copied() else {
                continue;
            };
            let old = known.and_then(|known| known.found.get(&mark.id));
            if let Some(old) = old {
                words.found.insert(mark.id.clone(), old.clone());
            }
            if old.is_some_and(|old| old.answers(&mark, &base)) {
                continue;
            }
            if let Some(text) = document.text.resident(mark.page) {
                let text = Passage::under(&mark, page, text);
                words.add(mark, base, Some(text));
            } else {
                let (_, marks) = unread.entry(mark.page).or_insert((page, Vec::new()));
                marks.push(mark);
            }
        }
        if let Some(next) = unread.keys().nth(COPY_PORTION_PAGES).copied() {
            unread.split_off(&next);
            words.more = true;
        }
        if unread.is_empty() {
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
            move |_, _, _| Stage::Read((words, unread)),
            move |(mut words, unread)| {
                let stopped = || stop.stopped();
                let (read, result) = read_marks(grant, revision, &unread, &stopped, || {});
                for (mark, text) in read {
                    words.add(mark, base, text);
                }
                if result.is_err() {
                    words.more = false;
                }
                (words, result)
            },
            |_, _, (words, result), _| {
                if let Err(error) = result {
                    crate::app_log::error(&format!("marked words could not be read: {error}"));
                }
                Some(words)
            },
        );
    }
}
