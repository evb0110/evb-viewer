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
    pub(super) fn is_incomplete(&self) -> bool {
        self.file_changed || self.unread > 0 || self.partial
    }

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
    /// True if the file changed while reading unread pages of this revision.
    file_changed: bool,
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
        self.found
            .insert(mark.id.clone(), Arc::new(Found { mark, base, text }));
    }
}

/// The marks to read by page, with the shape of each page.
type Unread = BTreeMap<usize, (PageBox, Vec<Mark>)>;

/// Resident pages whose marks are computed on the same worker without touching disk.
type Resident = BTreeMap<usize, (PageBox, Arc<Inventory>, Vec<Mark>)>;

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
    resident: Resident,
    unread: Unread,
}

impl AllWords {
    pub(super) fn pages_to_read(&self) -> u32 {
        (self.resident.len() + self.unread.len()) as u32
    }

    /// The marks whose words are here or still to read.
    pub(super) fn marks(&self) -> usize {
        let resident = self.resident.values().map(|(_, _, marks)| marks.len());
        let unread = self.unread.values().map(|(_, marks)| marks.len());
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
        let resident = std::mem::take(&mut self.resident);
        let unread = std::mem::take(&mut self.unread);
        let mut pages = 0;
        for (page, text, marks) in resident.into_values() {
            if stop.stopped() {
                return;
            }
            for mark in marks {
                if stop.stopped() {
                    return;
                }
                let passage = Passage::under(&mark, page, &text);
                self.found.insert(mark.id, Some(passage));
            }
            pages += 1;
            progress(pages);
        }
        if unread.is_empty() || stop.stopped() {
            return;
        }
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
        let Some(document) = self.document.as_ref() else {
            return false;
        };
        let Some(edits) = document.edits.as_ref() else {
            return false;
        };
        let Some(sidebar) = self.tab.sidebar.as_ref() else {
            return false;
        };
        let has_marks = edits.live().any(|entity| {
            Mark::of(entity).is_some_and(|mark| document.pages.get(mark.page - 1).is_some())
        });
        if !has_marks {
            return false;
        }
        if sidebar.marked_words.is_waiting() {
            return true;
        }
        match sidebar.marked_words.shown_entry() {
            Some((shown, words)) => shown.base != base || words.more,
            None => true,
        }
    }

    /// Unreadable, partly read, or file-changed gaps across ALL live text marks (not only the rows
    /// that matched the current filter). Empty while reading is still in flight.
    pub(super) fn marked_words_filter_gaps(&self) -> FilterGaps {
        if self.marked_words_reading() {
            return FilterGaps::default();
        }
        let Some(base) = self.marked_words_base() else {
            return FilterGaps::default();
        };
        let Some(document) = self.document.as_ref() else {
            return FilterGaps::default();
        };
        let Some(edits) = document.edits.as_ref() else {
            return FilterGaps::default();
        };
        let Some((shown, words)) = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|sidebar| sidebar.marked_words.shown_entry())
            .filter(|(shown, _)| shown.base == base)
        else {
            return FilterGaps::default();
        };
        let _ = shown;
        let mut gaps = FilterGaps {
            unread: 0,
            partial: false,
            file_changed: words.file_changed,
        };
        for mark in edits.live().filter_map(Mark::of) {
            if document.pages.get(mark.page - 1).is_none() {
                continue;
            }
            match words
                .found
                .get(&mark.id)
                .filter(|found| found.answers(&mark, &base))
                .and_then(|found| found.text.as_ref())
            {
                Some(passage) => {
                    if !passage.complete {
                        gaps.partial = true;
                    }
                }
                None => gaps.unread += 1,
            }
        }
        gaps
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
            let Some(page) = document.pages.get(mark.page - 1).copied() else {
                continue;
            };
            if let Some(text) = document.text.resident_arc(mark.page) {
                let (_, _, marks) = all
                    .resident
                    .entry(mark.page)
                    .or_insert_with(|| (page, text, Vec::new()));
                marks.push(mark);
            } else {
                let (_, marks) = all.unread.entry(mark.page).or_insert((page, Vec::new()));
                marks.push(mark);
            }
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
        let mut resident = Resident::new();
        let mut unread = Unread::new();
        for mark in edits.live().filter_map(Mark::of) {
            let Some(page) = document.pages.get(mark.page - 1).copied() else {
                continue;
            };
            if let Some(old) = known
                .and_then(|known| known.found.get(&mark.id))
                .filter(|old| old.answers(&mark, &base))
            {
                words.found.insert(mark.id.clone(), Arc::clone(old));
                continue;
            }
            if let Some(text) = document.text.resident_arc(mark.page) {
                let (_, _, marks) = resident
                    .entry(mark.page)
                    .or_insert_with(|| (page, text, Vec::new()));
                marks.push(mark);
            } else {
                let (_, marks) = unread.entry(mark.page).or_insert((page, Vec::new()));
                marks.push(mark);
            }
        }
        if let Some(next) = unread.keys().nth(COPY_PORTION_PAGES).copied() {
            unread.split_off(&next);
            words.more = true;
        }
        if resident.is_empty() && unread.is_empty() {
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
            move |_, _, _| Stage::Read((words, resident, unread)),
            move |(mut words, resident, unread)| {
                for (page, text, marks) in resident.into_values() {
                    for mark in marks {
                        if stop.stopped() {
                            return (words, Ok(()), true);
                        }
                        let passage = Passage::under(&mark, page, &text);
                        words.add(mark, base, Some(passage));
                    }
                }
                if unread.is_empty() {
                    return (words, Ok(()), stop.stopped());
                }
                let stopped = || stop.stopped();
                let (read, result) = read_marks(grant, revision, &unread, &stopped, || {});
                for (mark, text) in read {
                    words.add(mark, base, text);
                }
                if result.is_err() {
                    words.more = false;
                    if matches!(result, Err(ReadError::Changed(_))) {
                        words.file_changed = true;
                    }
                }
                (words, result, stop.stopped())
            },
            |_, _, (words, result, cancelled), _| {
                if cancelled {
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

#[cfg(test)]
mod tests {
    use super::super::{
        Viewer,
        tab::{Panel, tests as tab_tests},
    };
    use crate::{
        history::annotations::{Entity as AnnotationEntity, Identity, Kind},
        workspace::document::SharedDocument,
    };
    use gpui::{AppContext, TestAppContext};
    use serde_json::json;

    fn highlight(id: &str, left: f64) -> AnnotationEntity {
        let quad = json!({"left": left, "top": 0.08, "width": 0.1, "height": 0.05});
        AnnotationEntity {
            kind: Kind::TextMarkup,
            identity: Identity {
                id: id.into(),
                pdf_ref: Some(format!("{} 0 R", id.len() + 10)),
            },
            page_index: 0,
            revision: 0,
            persisted_revision: 0,
            deleted: false,
            author: None,
            materialized: false,
            image_data: None,
            fields: json!({
                "subtype": "Highlight",
                "contents": "",
                "color": "#ffd400",
                "opacity": 0.5,
                "quadPoints": [quad]
            })
            .as_object()
            .unwrap()
            .clone(),
        }
    }

    fn shown_word(viewer: &Viewer, id: &str) -> Option<String> {
        let base = viewer.marked_words_base()?;
        let entity = viewer.document.as_ref()?.edits.as_ref()?.get(id)?;
        let words = viewer.tab.sidebar.as_ref()?.marked_words.shown()?;
        words.get_for(entity, base).map(str::to_owned)
    }

    #[gpui::test]
    fn resident_marked_words_run_in_worker_and_keep_only_matching_entries_without_flicker(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, vcx) = tab_tests::editable_tab("marked-words-worker-keep", cx);
        vcx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                // Page reads "A😀": left=0.15 covers "A😀", left=0.18 covers "😀".
                edits
                    .import(vec![highlight("m1", 0.15), highlight("m2", 0.18)], "rev-1")
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.document.as_mut().unwrap().text =
                    crate::selection::tests::linked_page(json!([]));
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.read_marked_words(cx);
                let kept = &viewer.tab.sidebar.as_ref().unwrap().marked_words;
                assert!(
                    kept.is_waiting(),
                    "resident page must run on the background worker, not synchronously"
                );
            });
        });

        vcx.run_until_parked();
        let unchanged_arc = vcx.read(|cx| {
            let viewer = view.read(cx);
            let kept = &viewer.tab.sidebar.as_ref().unwrap().marked_words;
            assert!(!kept.is_waiting());
            assert_eq!(shown_word(viewer, "m1").as_deref(), Some("A😀"));
            assert_eq!(shown_word(viewer, "m2").as_deref(), Some("😀"));
            std::sync::Arc::clone(kept.shown().unwrap().found.get("m2").unwrap())
        });

        // Edit `m1` so its quad moves to cover only "😀", while `m2` stays untouched.
        // While the replacement worker is in flight:
        // - `m2` (unchanged) still answers immediately with no flicker.
        // - `m1` (moved) is pending (None), NEVER returning its outdated "A😀" words.
        vcx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let new_quad = json!({"left": 0.18, "top": 0.08, "width": 0.1, "height": 0.05});
                edits
                    .update(
                        "m1",
                        json!({"quadPoints": [new_quad]})
                            .as_object()
                            .unwrap()
                            .clone(),
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.read_marked_words(cx);
                let kept = &viewer.tab.sidebar.as_ref().unwrap().marked_words;
                assert!(kept.is_waiting());
                assert_eq!(
                    shown_word(viewer, "m2").as_deref(),
                    Some("😀"),
                    "unchanged mark must keep its words without flicker"
                );
                assert_eq!(
                    shown_word(viewer, "m1"),
                    None,
                    "changed mark must be pending, not outdated words"
                );
            });
        });

        vcx.run_until_parked();
        vcx.read(|cx| {
            let viewer = view.read(cx);
            let kept = &viewer.tab.sidebar.as_ref().unwrap().marked_words;
            assert!(!kept.is_waiting());
            assert_eq!(shown_word(viewer, "m1").as_deref(), Some("😀"));
            assert_eq!(shown_word(viewer, "m2").as_deref(), Some("😀"));
            let after_arc = kept.shown().unwrap().found.get("m2").unwrap();
            assert!(
                std::sync::Arc::ptr_eq(&unchanged_arc, after_arc),
                "unchanged accepted entry must be shared via Arc rather than cloned"
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn marked_words_handles_superseded_order_changed_document_and_closed_tab(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, vcx) = tab_tests::editable_tab("marked-words-order-doc-close", cx);

        // 1. Order of answers: start read for edit 1 ("A😀"), supersede immediately with edit 2
        //    ("😀") before parking. Edit 2 must win and edit 1 must not overwrite it.
        vcx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.import(vec![highlight("m1", 0.15)], "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.document.as_mut().unwrap().text =
                    crate::selection::tests::linked_page(json!([]));
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.read_marked_words(cx);

                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let new_quad = json!({"left": 0.18, "top": 0.08, "width": 0.1, "height": 0.05});
                edits
                    .update(
                        "m1",
                        json!({"quadPoints": [new_quad]})
                            .as_object()
                            .unwrap()
                            .clone(),
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.read_marked_words(cx);
            });
        });
        vcx.run_until_parked();
        vcx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(shown_word(viewer, "m1").as_deref(), Some("😀"));
        });

        // 2. Changed document in between: start a worker read on doc A, switch to doc B before
        //    parking -> old doc's words are forgotten and cannot land on doc B.
        let other_path = dir.join("other.pdf");
        std::fs::write(&other_path, b"%PDF-1.4\n").unwrap();
        let mut other_edits = crate::pilot_edit::PilotEdit::new(other_path.clone(), None);
        other_edits
            .import(vec![highlight("m-other", 0.15)], "rev-2")
            .unwrap();
        vcx.update(|_, cx| {
            let other_shared = cx.new(|cx| {
                SharedDocument::new(other_path.clone(), "rev-2".into(), Some(other_edits), cx)
            });
            view.update(cx, |viewer, cx| {
                // Start a fresh read on doc A.
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let quad_a = json!({"left": 0.15, "top": 0.08, "width": 0.1, "height": 0.05});
                edits
                    .update(
                        "m1",
                        json!({"quadPoints": [quad_a]}).as_object().unwrap().clone(),
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.read_marked_words(cx);
                assert!(
                    viewer
                        .tab
                        .sidebar
                        .as_ref()
                        .unwrap()
                        .marked_words
                        .is_waiting()
                );

                // Switch to doc B while doc A's worker is in flight.
                let edits_b = other_shared.read(cx).edits.clone();
                viewer.bind_owner_for_test(other_shared, cx);
                if let Some(doc) = viewer.document.as_mut() {
                    doc.id = 2;
                    doc.edits = edits_b;
                }
                viewer.read_marked_words(cx);
                let kept = &viewer.tab.sidebar.as_ref().unwrap().marked_words;
                assert!(
                    kept.shown().is_none(),
                    "switching documents must forget the previous document's words"
                );
            });
        });
        vcx.run_until_parked();
        vcx.read(|cx| {
            let viewer = view.read(cx);
            let kept = &viewer.tab.sidebar.as_ref().unwrap().marked_words;
            let shown = kept.shown().expect("doc B words must land");
            assert_eq!(shown_word(viewer, "m-other").as_deref(), Some("A😀"));
            assert!(
                !shown.found.contains_key("m1"),
                "doc A mark must not leak into doc B"
            );
        });

        // 3. Closed tab while a resident worker is in flight finishes cleanly without panic.
        vcx.update(|window, cx| {
            view.update(cx, |viewer: &mut Viewer, cx| {
                viewer.tab.sidebar.as_mut().unwrap().marked_words.forget();
                viewer.read_marked_words(cx);
                assert!(
                    viewer
                        .tab
                        .sidebar
                        .as_ref()
                        .unwrap()
                        .marked_words
                        .is_waiting()
                );
            });
            window.remove_window();
        });
        drop(view);
        cx.run_until_parked();

        let _ = std::fs::remove_dir_all(dir);
    }
}
