//! The words under the document's highlights, underlines and other text marks, for the annotations
//! list. The file holds only where a mark lies, so its words come from the page's text: from the page
//! on the screen at once, from the other pages in the background, some pages at a time.
use super::Viewer;
use crate::{
    history::annotations::{Entity, Kind},
    jobs::Stop,
    layout::PageBox,
    pilot_edit::geometry::Rect,
    selection::copy::{COPY_PORTION_PAGES, read_pages},
    ui::kept::{Kept, Stage},
};
use gpui::{Context, EntityId};
use std::collections::{BTreeMap, HashMap};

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

#[derive(Clone)]
struct Found {
    mark: Mark,
    base: Base,
    /// `None`: the page could not be read.
    text: Option<String>,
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
        self.found.get(id)?.text.as_deref()
    }

    fn add(&mut self, mark: Mark, base: Base, text: Option<String>) {
        self.found
            .insert(mark.id.clone(), Found { mark, base, text });
    }
}

impl Viewer {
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
        let mut unread: BTreeMap<usize, (PageBox, Vec<Mark>)> = BTreeMap::new();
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
            if let Some(text) = document.text.page_text(mark.page) {
                let text = text.words_under(page, &mark.rects);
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
            move |(mut words, mut unread)| {
                let pages: Vec<usize> = unread.keys().copied().collect();
                let stopped = || stop.stopped();
                let result = read_pages(grant, revision, pages, &stopped, |page, text| {
                    let Some((shape, marks)) = unread.remove(&page) else {
                        return;
                    };
                    for mark in marks {
                        let text = text.as_ref().ok();
                        let under = text.map(|text| text.words_under(shape, &mark.rects));
                        words.add(mark, base, under);
                    }
                });
                if result.is_err() {
                    // The file cannot be read, so neither can the pages after these.
                    words.more = false;
                    for (_, marks) in unread.into_values() {
                        for mark in marks {
                            words.add(mark, base, None);
                        }
                    }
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
