//! A document's scan cleanup review (section 11.2 "lifetimes"): the reader's choices, their undo, and
//! the detection measured for them. It belongs to the shared document, so it outlives the workspace
//! that shows it and every view of the document sees the same review. Detection only prepares a
//! cleanup, so leaving the last workspace drops it, unless a cleanup was asked for.
//!
//! Detection is asked for a pair, the bytes and the detection signature of the choices. Only the
//! detection asked for last may settle: one that finishes after the bytes or the choices moved on is
//! dropped, and its records are never shown or used. Detection never writes a choice, so a crop, a
//! cut or a turn the reader set stays as set whatever detection finishes later (SC06).
//!
//! The review's undo belongs to the open document so leaving and reopening the Scan Cleanup screen
//! while the file stays open in its tab keeps both hand changes and Undo; closing the document
//! drops them. Nobody reaches an annotation's undo from the cleanup workspace.
use super::{
    findings::{SizeWarnings, size_outlier_key},
    job::{Basis, MatchedSizeReview, Records, Summary, matched_size_signature},
    preferences,
    settings::{Options, PageOverride},
};
use crate::{
    history::pages::{PageMap, Slot},
    jobs::{
        Stop,
        eta::{Estimate, Turns},
    },
};
use futures::channel::oneshot;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// Review edits kept for undo, as the text review keeps 100.
const UNDO_LIMIT: usize = 100;
/// Settled matched-size reviews kept across recent option signatures (matching Stable).
const MATCHED_SIZE_REVIEWS_KEPT: usize = 8;
/// Page operations whose gone pages keep their choices for Undo and Redo.
const OPERATIONS_KEPT: usize = 32;

/// A page takes about this much longer to clean than to check.
const CLEANING: f32 = 3.0;
/// The share of preparing the input in runs that need a private copy.
const COPYING: f32 = 0.05;
/// The part of a run with original images that measures the pages. Measuring one takes about as long
/// as checking it, and converting it then only links the source page.
const MEASURING: f32 = 0.95;
/// The share of putting the new file together and writing it, after the last page.
const FINISHING: f32 = 0.04;

/// How full the one bar of an asked-for cleanup is, from the request to its end. Checking the rest
/// of the pages, measuring and cleaning each have a share, given once per run, and the highest part
/// of it seen. Measuring and cleaning may take turns, with counts for the whole run.
/// What follows the last page has a small share, so it is full only when the new file is opened.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Filled {
    /// The share of checking.
    checking: f32,
    /// The share of measuring in what checking leaves.
    measuring: f32,
    checked: f32,
    /// A leased working revision needs no copy and gives all this time to the pages.
    copied: Option<f32>,
    measured: f32,
    converted: f32,
    /// Half when the new file is put together, all when it is opened.
    finished: f32,
}

impl Filled {
    fn reach(part: &mut f32, done: u32, total: u32) {
        if total > 0 {
            *part = part.max((done as f32 / total as f32).min(1.0));
        }
    }

    /// Exactly 1 only when nothing is left.
    fn now(&self) -> f32 {
        let pages = self.measuring * (1.0 - self.measured)
            + (1.0 - self.measuring) * (1.0 - self.converted);
        let pages = self.copied.map_or(pages, |copied| {
            COPYING * (1.0 - copied) + (1.0 - COPYING) * pages
        });
        let run = (1.0 - FINISHING) * pages + FINISHING * (1.0 - self.finished);
        1.0 - self.checking * (1.0 - self.checked) - (1.0 - self.checking) * run
    }
}

/// A detection that runs.
pub struct Detecting {
    pub serial: u64,
    pub basis: Basis,
    pub detection: String,
    pub stop: Stop,
    pub done: u32,
    pub total: u32,
    pub estimate: Estimate,
}

/// Why no records fit, when detection ended without them.
#[derive(Clone, Debug, PartialEq)]
pub enum Ended {
    /// The reader stopped it; it starts again only when asked.
    Stopped,
    Failed(String),
}

/// A cleanup that runs (`scan-convert` of every page, or of the chosen ones).
pub struct Running {
    pub serial: u64,
    pub stop: Stop,
    pub done: u32,
    pub total: u32,
    pub estimate: Turns,
    /// Ordered 1-based source pages participating in this cleanup run (PR-S14).
    pub pages: Vec<u32>,
    phase: RunPhase,
    /// Edits hide the frozen run's receipts until it next reports a conversion.
    hide_receipts: bool,
    /// Frozen settings snapshot captured when this cleanup run was requested.
    pub options: Options,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunPhase {
    Copying,
    Analyzing,
    Converting,
}

impl Running {
    /// During preparation the counts are a percentage, not pages.
    pub fn copying(&self) -> bool {
        self.phase == RunPhase::Copying
    }

    /// The counts are pages of the new file, not of the measuring before it.
    pub fn converts(&self) -> bool {
        self.phase == RunPhase::Converting && self.total > 0
    }
}

/// Per-page status shown in the scan-cleanup thumbnail rail (PR-S14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageRunState {
    Idle,
    Detecting,
    Processing,
    Processed,
}

/// How the last cleanup ended.
#[derive(Clone, Debug, PartialEq)]
pub enum RunEnd {
    /// Its output opened as a new document.
    Opened(Summary),
    Stopped,
    /// The interface key of why, and what the engine said about it.
    Failed(&'static str, Option<String>),
}

/// A cleanup run queued while detection is in flight (PR-S04).
pub struct QueuedRun {
    /// From `Review::admit_run`; the run keeps it when it starts.
    pub serial: u64,
    pub pages: Option<Vec<u32>>,
    pub source: gpui::WeakEntity<crate::viewport::Viewer>,
    /// Frozen settings snapshot captured when Run was requested.
    pub options: Options,
    /// Admitted document basis and read lease captured when Run was requested.
    pub basis: Basis,
    pub lease: crate::pilot_edit::OcrBasis,
    /// Frozen annotation and metadata edits captured when Run was requested.
    pub output_edits: crate::pilot_edit::OutputEdits,
    pub edits: crate::pilot_edit::PilotEdit,
}

/// The input edition and choices are fixed for both the corrected scan
/// and the subsequent book. Only the complete book can reach adoption.
pub(crate) struct Preparation {
    pub stop: Stop,
    pub generation: u64,
    pub content: u64,
    pub records: Arc<Records>,
    pub options: Options,
    pub shown: Option<Proof>,
    pub book: Option<std::sync::mpsc::Receiver<super::job::Cleaned>>,
}

pub(crate) struct Proof {
    pub opened: crate::viewport::Opened,
    pub pages: super::job::OutputPages,
    pub corrected: Option<super::job::Cleaned>,
    pub size_review: Option<MatchedSizeReview>,
}

impl Preparation {
    pub(crate) fn matches(
        &self,
        generation: u64,
        content: u64,
        records: &Arc<Records>,
        options: &Options,
    ) -> bool {
        self.generation == generation
            && self.content == content
            && Arc::ptr_eq(&self.records, records)
            && &self.options == options
    }
}

impl Drop for Preparation {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

/// Sparse diff recorded for one undoable edit (PR-S06): replaying it touches only the document
/// fields and exact page entries that edit changed, leaving later edits on other pages intact.
#[derive(Clone, Debug, PartialEq)]
struct EditDelta {
    /// Non-`page_overrides` options snapshot before/after, present only if a document-level field changed.
    document: Option<(Options, Options)>,
    /// `(page, before, after)` for each page whose entry in `page_overrides` changed.
    pages: Vec<(u32, Option<PageOverride>, Option<PageOverride>)>,
    /// `(id, before, after)` for each gone page whose choice this edit changed.
    gone: Vec<(u64, PageOverride, PageOverride)>,
}

/// What each page that is gone had, by an id of its own. The history steps change it as they change the
/// pages that are here, so a page that returns fits every one of them. Pages that never had an entry of
/// their own share an id, because they inherit the same in every step.
pub type Gone = BTreeMap<u64, PageOverride>;

/// The pages that one change of the document brought back and took away, by their ids in `Gone`. The rest
/// of what choices loaded later need to follow it as the live ones did.
#[derive(Clone, Default)]
pub struct Carried {
    returning: BTreeMap<u32, u64>,
    leaving: BTreeMap<u32, u64>,
}

/// Follow both present and missing pages. A later change can bring a missing page back by id.
pub fn replay<'a>(
    (mut options, mut gone): (Options, Gone),
    changes: impl IntoIterator<Item = (&'a PageMap, &'a Carried)>,
) -> (Options, Gone) {
    for (map, carried) in changes {
        let carry = Carry {
            map,
            returning: carried.returning.clone(),
            leaving: carried.leaving.clone(),
        };
        carry.apply_live(&mut options, &mut gone);
    }
    (options, gone)
}

impl EditDelta {
    fn from_pair(before: &Options, after: &Options) -> Option<Self> {
        let mut doc_before = before.clone();
        doc_before.page_overrides.clear();
        let mut doc_after = after.clone();
        doc_after.page_overrides.clear();
        let document = (doc_before != doc_after).then_some((doc_before, doc_after));

        let mut all_pages = BTreeSet::new();
        all_pages.extend(before.page_overrides.keys().copied());
        all_pages.extend(after.page_overrides.keys().copied());
        let pages: Vec<_> = all_pages
            .into_iter()
            .filter_map(|page| {
                let prev = before.page_overrides.get(&page).cloned();
                let next = after.page_overrides.get(&page).cloned();
                (prev != next).then_some((page, prev, next))
            })
            .collect();

        if document.is_none() && pages.is_empty() {
            return None;
        }
        Some(Self {
            document,
            pages,
            gone: Vec::new(),
        })
    }

    /// Whether it changes anything but pages that are gone.
    fn is_seen(&self) -> bool {
        self.document.is_some() || !self.pages.is_empty()
    }

    fn apply_document(target: &mut Options, source: &Options) {
        let kept = std::mem::take(&mut target.page_overrides);
        *target = source.clone();
        target.page_overrides = kept;
    }

    fn undo(&self, target: &mut Options, gone: &mut Gone) {
        for (id, before, _) in &self.gone {
            gone.insert(*id, before.clone());
        }
        if let Some((before, _)) = &self.document {
            Self::apply_document(target, before);
        }
        for (page, prev, _) in &self.pages {
            match prev {
                Some(override_val) => {
                    target.page_overrides.insert(*page, override_val.clone());
                }
                None => {
                    target.page_overrides.remove(page);
                }
            }
        }
    }

    fn redo(&self, target: &mut Options, gone: &mut Gone) {
        for (id, _, after) in &self.gone {
            gone.insert(*id, after.clone());
        }
        if let Some((_, after)) = &self.document {
            Self::apply_document(target, after);
        }
        for (page, _, next) in &self.pages {
            match next {
                Some(override_val) => {
                    target.page_overrides.insert(*page, override_val.clone());
                }
                None => {
                    target.page_overrides.remove(page);
                }
            }
        }
    }

    fn rebase_on_loaded(&mut self, base: &Options, loaded: &Options, gone: &Gone) {
        for (id, before, after) in &mut self.gone {
            merge_gone(base, gone, *id, before);
            merge_gone(base, gone, *id, after);
        }
        if let Some((before, after)) = &mut self.document {
            let mut loaded_doc = loaded.clone();
            loaded_doc.page_overrides.clear();
            *before = preferences::merge_edits(base, &loaded_doc, before);
            *after = preferences::merge_edits(base, &loaded_doc, after);
        }
        for (page, prev, next) in &mut self.pages {
            let loaded_page = loaded.page_overrides.get(page).cloned();
            let merge_opt = |edited: &Option<PageOverride>| -> Option<PageOverride> {
                match (&loaded_page, edited) {
                    (None, None) => None,
                    (Some(l), None) => Some(l.clone()),
                    (_, Some(e)) => {
                        let mut tmp = Options {
                            page_overrides: BTreeMap::from([(*page, e.clone())]),
                            ..Options::default()
                        };
                        tmp = preferences::merge_edits(&Options::default(), loaded, &tmp);
                        tmp.page_overrides.get(page).cloned()
                    }
                }
            };
            *prev = merge_opt(prev);
            *next = merge_opt(next);
        }
    }
}

/// Puts `choice`, made for the gone page `id` before the choices in `loaded` arrived, on what they have for it.
fn merge_gone(base: &Options, loaded: &Gone, id: u64, choice: &mut PageOverride) {
    if let Some(loaded) = loaded.get(&id) {
        *choice = preferences::merge_page_override(&base.page_override_defaults, loaded, choice);
    }
}

/// The one way choices follow their pages through a change of the document, for the live choices, every
/// step of their history and the stored ones.
///
/// Coordinates fit only the page they were drawn on, so a page drawn anew or added gets none, not even
/// from the defaults that every page inherits. Every other choice stays with its page. A page that the
/// change brings back has what it had in the same step before it went, and what it had inherited there it
/// inherits again.
pub(crate) struct Carry<'a> {
    map: &'a PageMap,
    /// The ids in `Gone` of the pages the change brings back or draws as they were, by their new numbers.
    returning: BTreeMap<u32, u64>,
    /// The ids for the pages it takes away or draws anew, by their old numbers.
    leaving: BTreeMap<u32, u64>,
}

impl<'a> Carry<'a> {
    pub fn new(map: &'a PageMap) -> Self {
        Self {
            map,
            returning: BTreeMap::new(),
            leaving: BTreeMap::new(),
        }
    }

    /// The entry that `page`, numbered from one after the change, gets from the choices before it.
    fn entry(&self, before: &Options, gone: &Gone, page: u32) -> Option<PageOverride> {
        let defaults = &before.page_override_defaults;
        let own = self.returning.get(&page).and_then(|id| gone.get(id));
        let slot = self.map.slots().get(page.checked_sub(1)? as usize)?;
        let choice = match (slot, own) {
            (Slot::From(old), _) if !self.map.redrawn(page - 1) => {
                return before.page_overrides.get(&(old + 1)).cloned();
            }
            (Slot::Inserted, Some(own)) => own.clone(),
            (slot, drawn) => {
                let mut choice = match slot {
                    Slot::From(old) => before.page(old + 1),
                    Slot::Inserted => defaults.clone(),
                };
                choice.take_geometry(drawn.cloned().unwrap_or_default());
                choice
            }
        };
        (choice != *defaults).then_some(choice)
    }

    fn entries(&self, before: &Options, gone: &Gone) -> BTreeMap<u32, PageOverride> {
        (1..=self.map.next_count())
            .filter_map(|page| Some((page, self.entry(before, gone, page)?)))
            .collect()
    }

    /// Moves `options` to the pages after the change.
    pub fn apply(&self, options: &mut Options) {
        options.page_overrides = self.entries(options, &Gone::new());
    }

    /// Moves the live choices to the pages after the change.
    fn apply_live(&self, options: &mut Options, gone: &mut Gone) {
        let entries = self.entries(options, gone);
        for id in self.returning.values() {
            gone.remove(id);
        }
        for (page, id) in &self.leaving {
            gone.insert(*id, options.page(*page));
        }
        options.page_overrides = entries;
    }

    /// Moves the edits that `stack` undoes or redoes, the next one last, from `state` and `gone`: the
    /// choices before the change. `became` tells where their pages went. An edit that changed only
    /// coordinates or pages that are gone for good is dropped.
    fn steps(
        &self,
        stack: &mut Vec<EditDelta>,
        became: &PageMap,
        mut state: Options,
        mut gone: Gone,
        undo: bool,
    ) {
        let returned: BTreeSet<u64> = self.returning.values().copied().collect();
        for delta in stack.iter_mut().rev() {
            let touched: BTreeSet<u32> = delta.pages.iter().map(|(page, ..)| *page).collect();
            let defaults_change = delta.document.as_ref().is_some_and(|(before, after)| {
                before.page_override_defaults != after.page_override_defaults
            });
            let mut pages: BTreeSet<u32> = touched
                .iter()
                .filter_map(
                    |page| match became.slots().get(page.checked_sub(1)? as usize)? {
                        Slot::From(next) => Some(next + 1),
                        Slot::Inserted => None,
                    },
                )
                .collect();
            if defaults_change || delta.gone.iter().any(|(id, ..)| returned.contains(id)) {
                pages.extend(self.map.not_as_before());
            }
            // One page answers for all that share its id.
            let leaving: BTreeMap<u64, u32> = self
                .leaving
                .iter()
                .filter(|(page, _)| defaults_change || touched.contains(page))
                .map(|(page, id)| (*id, *page))
                .collect();
            let look = |state: &Options, gone: &Gone| -> (Vec<_>, Vec<_>) {
                (
                    pages
                        .iter()
                        .map(|page| self.entry(state, gone, *page))
                        .collect(),
                    leaving.values().map(|page| state.page(*page)).collect(),
                )
            };
            let here = look(&state, &gone);
            if undo {
                delta.undo(&mut state, &mut gone);
            } else {
                delta.redo(&mut state, &mut gone);
            }
            let there = look(&state, &gone);
            let (before, after) = if undo { (there, here) } else { (here, there) };
            delta.pages = changes(pages, before.0, after.0);
            delta.gone.retain(|(id, ..)| !returned.contains(id));
            delta
                .gone
                .extend(changes(leaving.into_keys(), before.1, after.1));
        }
        stack.retain(|delta| delta.is_seen() || !delta.gone.is_empty());
    }
}

/// The keys whose value `before` is not the one `after`, with both.
fn changes<K, V: PartialEq>(
    keys: impl IntoIterator<Item = K>,
    before: Vec<V>,
    after: Vec<V>,
) -> Vec<(K, V, V)> {
    keys.into_iter()
        .zip(before.into_iter().zip(after))
        .filter(|(_, (before, after))| before != after)
        .map(|(key, (before, after))| (key, before, after))
        .collect()
}

/// The initiating view has first claim. Keep it weak so closing a view can still stop a run.
pub struct PendingOutput {
    pub source: gpui::WeakEntity<crate::viewport::Viewer>,
    pub document: gpui::Entity<crate::workspace::document::SharedDocument>,
}

/// Lifecycle of reading `<profile>/scan-cleanup-settings.json` for this document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadState {
    #[default]
    Unloaded,
    Loading,
    Loaded,
    Failed,
}

static NEXT_STORED_CHOICES_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Default)]
struct StoredState {
    /// Choices last read from or durably written to disk, by the pages of the file. `None` after
    /// a Save gave the file new bytes: the next write replaces what is stored for them.
    base: Option<Options>,
    /// Targets whose bytes replaced the settings file on disk before their directory flush failed.
    /// Kept until a write succeeds durably so a subsequent Undo replaces the unconfirmed value
    /// while `base` stays at the last durable state if the unsynced rename did not survive.
    uncertain: Vec<Options>,
    /// `(general, loaded)` recorded once a background load catches up after a pre-load flush,
    /// so any still-queued pre-load write rebases into the loaded frame instead of erasing it.
    rebase: Option<(Options, Options)>,
    submitted: u64,
    written: u64,
    replaced: bool,
}

/// Single owner of the last choices really stored on disk for one `OnDisk` and which submitted
/// writes are still owed to disk.
#[derive(Clone, Debug)]
pub struct StoredChoices {
    id: u64,
    state: Arc<Mutex<StoredState>>,
}

impl Default for StoredChoices {
    fn default() -> Self {
        Self {
            id: NEXT_STORED_CHOICES_ID.fetch_add(1, Ordering::Relaxed),
            state: Arc::default(),
        }
    }
}

impl StoredChoices {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn set_base(&self, base: Option<Options>) {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .base = base;
    }

    pub fn rebase_loaded(&self, general: Options, loaded: Options) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.base = Some(match &state.base {
            Some(base) => preferences::merge_edits(&general, &loaded, base),
            None => loaded.clone(),
        });
        for pending in &mut state.uncertain {
            *pending = preferences::merge_edits(&general, &loaded, pending);
        }
        state.rebase = Some((general, loaded));
    }

    pub fn submit(&self) -> u64 {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.submitted += 1;
        state.submitted
    }

    /// Prepares `(base, uncertain, target, rebased)` against the last durable state and the actual
    /// entry currently on disk under the preferences write lock. Preserved pages that were deleted
    /// or turned in an unsaved working copy keep what is stored for them.
    pub fn prepare(
        &self,
        options: &Options,
        preserved: &[u32],
        pre_load: bool,
        previous: Option<&Options>,
    ) -> (Option<Options>, Vec<Options>, Options, bool) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (mut target, rebased) = match (pre_load, &state.rebase) {
            (true, Some((general, loaded))) => {
                (preferences::merge_edits(general, loaded, options), true)
            }
            _ => (options.clone(), false),
        };
        let preserved_source = if state.uncertain.is_empty() {
            state.base.as_ref()
        } else {
            previous.or(state.base.as_ref())
        };
        if let Some(source) = preserved_source {
            for &page in preserved {
                target.set_page(page, source.page(page));
            }
        }
        (state.base.clone(), state.uncertain.clone(), target, rebased)
    }

    /// Advances the stored base only once a write actually succeeded durably on disk.
    pub fn mark_stored(&self, seq: u64, written: Options, pre_load: bool, rebased: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let stored = match (pre_load && !rebased, &state.rebase) {
            (true, Some((general, loaded))) => preferences::merge_edits(general, loaded, &written),
            _ => written,
        };
        state.base = Some(stored);
        state.uncertain.clear();
        state.written = state.written.max(seq);
    }

    /// Records a write whose replacement succeeded on disk before its directory flush failed.
    /// Does not advance `base` or `written`: the write remains owed until a later write succeeds.
    pub fn mark_uncertain(&self, written: Options, pre_load: bool, rebased: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let stored = match (pre_load && !rebased, &state.rebase) {
            (true, Some((general, loaded))) => preferences::merge_edits(general, loaded, &written),
            _ => written,
        };
        if !state.uncertain.contains(&stored) {
            state.uncertain.push(stored);
        }
    }

    pub fn is_latest(&self, seq: u64) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .submitted
            == seq
    }

    pub fn has_owed(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.submitted > state.written
    }

    pub fn mark_replaced(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .replaced = true;
    }

    pub fn is_replaced(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .replaced
    }
}

/// The document's file, as the key of its saved choices.
#[derive(Clone, Debug)]
pub struct OnDisk {
    /// The generation of the document whose pages are the file's.
    pub generation: u64,
    pub file: preferences::FileId,
    /// Known once it was needed.
    pub sha256: Option<String>,
    /// Only a proven opening or Save receipt can identify pages in a checkpoint.
    pub checkpoint_sha256: Option<String>,
    /// The settings digest, as a Save that may replace the file finds it out while it runs.
    pub before_save: Arc<std::sync::OnceLock<String>>,
    /// First choices for this generation, before a worker writes edits the review
    /// made while loading. Missing pages belong to Undo, never to the saved file.
    pub before_edits: Arc<std::sync::OnceLock<(Options, Gone)>>,
    /// Last choices really read from or stored on disk, and which submitted writes remain owed.
    pub stored: StoredChoices,
}

impl OnDisk {
    pub fn known_hash(&self, checkpoint: bool) -> Option<&String> {
        if checkpoint {
            self.checkpoint_sha256.as_ref()
        } else {
            self.sha256.as_ref()
        }
    }

    pub fn new(generation: u64, file: preferences::FileId) -> Self {
        Self {
            generation,
            file,
            sha256: None,
            checkpoint_sha256: None,
            before_save: Arc::default(),
            before_edits: Arc::default(),
            stored: StoredChoices::default(),
        }
    }
}

/// Offers OCR on a cleanup's output until every page is known to have text. What is known belongs to a
/// file revision, so an Undo or Redo of the bytes brings back what was known of that side.
pub struct OcrOffer {
    revision: u64,
    /// The pages OCR has read or seen to have text, by revision. Always names `revision`.
    covered: BTreeMap<u64, BTreeSet<u32>>,
}

impl OcrOffer {
    pub fn new(revision: u64) -> Self {
        Self {
            revision,
            covered: BTreeMap::from([(revision, BTreeSet::new())]),
        }
    }

    /// `revision` is current now. A new one starts with the pages of the last, moved as `map` says.
    pub fn revised(&mut self, revision: u64, map: Option<&PageMap>) {
        let last = std::mem::replace(&mut self.revision, revision);
        if self.covered.contains_key(&revision) {
            return;
        }
        let last = &self.covered[&last];
        let pages = match map {
            Some(map) => (1u32..)
                .zip(map.slots())
                .filter(|(_, slot)| matches!(slot, Slot::From(old) if last.contains(&(old + 1))))
                .map(|(page, _)| page)
                .collect(),
            None => last.clone(),
        };
        self.covered.insert(revision, pages);
    }

    /// `pages` of `revision` have text, or OCR has read them.
    pub fn cover(&mut self, revision: u64, pages: impl IntoIterator<Item = u32>) {
        if let Some(covered) = self.covered.get_mut(&revision) {
            covered.extend(pages);
        }
    }

    /// Whether one of the `total` pages of the current revision is still not covered.
    pub fn stands(&self, total: u32) -> bool {
        let covered = &self.covered[&self.revision];
        total == 0 || (1..=total).any(|page| !covered.contains(&page))
    }
}

#[derive(Default)]
pub struct Review {
    checkpoint: std::cell::OnceCell<String>,
    pub options: Options,
    /// Monotonic counter bumped whenever choices, detection records, detection end state, or
    /// size warnings change so top-row UI summaries stay O(1) across repeated frames.
    revision: u64,
    undo: Vec<EditDelta>,
    redo: Vec<EditDelta>,
    /// The last finished detection. Read it through `current`.
    records: Option<Arc<Records>>,
    pub detecting: Option<Detecting>,
    /// How detection of `(basis, signature)` ended without records.
    ended: Option<(Basis, String, Ended)>,
    serial: u64,
    pub run: Option<Running>,
    pub(crate) preparation: Option<Preparation>,
    pub(crate) correction: Option<u32>,
    filled: Filled,
    /// Pages the detection had checked when the queued cleanup was asked for.
    checked_before: u32,
    /// The last workspace showing the review closed, so only a queued cleanup needs detection.
    unwatched: bool,
    /// Source pages already completed in the current or most recent cleanup run (PR-S14).
    pub processed_pages: BTreeSet<u32>,
    #[cfg(test)]
    mark_attempts: usize,
    /// A cleanup run waiting for detection to finish before starting (PR-S04).
    pub queued_run: Option<QueuedRun>,
    pub ran: Option<RunEnd>,
    /// Monotonic counter identifying each recorded `ran` outcome so a stale Dismiss cannot
    /// clear a newer failure.
    ran_serial: u64,
    /// Document generation that `matched_size_reviews` and `size_warnings` were built for.
    size_review_generation: u64,
    /// Settled matched-size reviews from detection and base previews, keyed by signature.
    matched_size_reviews: Vec<(String, MatchedSizeReview)>,
    /// Measured outlier keys explicitly acknowledged ("Keep this size").
    pub acknowledged_size_keys: BTreeSet<String>,
    /// Cached page-indexed size warnings for the current options, reviews, and acknowledgments.
    size_warnings: Arc<SizeWarnings>,
    /// The pages a page operation took away or drew anew, by its file checkpoint: their numbers before
    /// it, and their ids in `gone`. Taking the operation back returns them, while a genuinely inserted
    /// page still inherits the defaults.
    left: Vec<(u64, BTreeMap<u32, u64>)>,
    gone: Gone,
    next_gone: u64,
    /// A finished cleanup's output, until a view of this document hands it to its window.
    pub output: Option<PendingOutput>,
    /// This document is a cleanup's output: what the run reported, until the reader dismisses it.
    pub made: Option<Summary>,
    /// Whether `made` came from a selected-pages partial cleanup run.
    pub made_partial: bool,
    /// Set when some page of the output may have no text.
    pub ocr_offer: Option<OcrOffer>,
    /// Whether the saved choices have been read (or failed to read).
    pub load_state: LoadState,
    /// The file whose pages the choices fit: as opened, or as last saved.
    pub on_disk: Option<OnDisk>,
    /// The file that the stored choices are still read from, while no write has taken them along to
    /// `on_disk`. Saves that follow each other read them there, not from a file in between.
    pub carried_from: Option<OnDisk>,
    /// This document's own choices changed since they were last written.
    pub document_dirty: bool,
    /// The general preferences a flush read before the first load brought this document's own
    /// choices: that load still has to add them, below what was edited since.
    pub choices_due: Option<Options>,
    /// Bumped by each edit; only the newest schedules a debounced write of the saved choices.
    pub saves: u64,
    /// Monotonic edit generation awaiting persistence; compared with `prefs_saved`.
    pub prefs_dirty: u64,
    /// The document-wide preference fields changed since the last write.
    pub pending_prefs_patch: preferences::GeneralPatch,
    /// Why the last write left the document's own choices out, until one stores them.
    pub not_stored: Option<preferences::NotStored>,
    /// Highest `prefs_dirty` generation confirmed written to disk.
    pub prefs_saved: u64,
    /// Whether a background preference write is currently in flight.
    pub prefs_writing: bool,
    /// Number of consecutive automatic retries attempted for the current failed write.
    pub prefs_retries: u32,
    /// Waiters awaiting the pending preference write to settle (flush on close or shutdown).
    pub prefs_flushes: Vec<oneshot::Sender<bool>>,
}

impl Review {
    /// The reader has closed the notice of the cleanup that made this document, or kept its result.
    pub fn close_notice(&mut self) {
        self.made = None;
        self.made_partial = false;
        self.ocr_offer = None;
    }

    /// The review of a document whose pages `on_disk` holds, `None` when no file does.
    pub fn of_file(on_disk: Option<OnDisk>) -> Self {
        Self {
            on_disk,
            ..Default::default()
        }
    }

    pub fn clear_page_choices(&mut self) {
        self.checkpoint.take();
        self.forget_history();
        self.left.clear();
        self.gone.clear();
        self.load_state = LoadState::Unloaded;
        self.choices_due = None;
        self.carried_from = None;
        if let Some(d) = self.on_disk.take() {
            self.on_disk = Some(OnDisk::new(d.generation, d.file));
        }
    }

    pub fn checkpoint(&self) -> Option<String> {
        let o = &self.options;
        if o.page_overrides.is_empty() && o.page_override_defaults.is_default() {
            return None;
        }
        Some(
            self.checkpoint
                .get_or_init(|| Self::encode_pages(o))
                .clone(),
        )
    }

    pub fn encode_pages(o: &Options) -> String {
        let mut pages = serde_json::json!({
            "pageOverrideDefaults":o.page_override_defaults, "overrides":o.page_overrides
        });
        let remember = |value: &mut serde_json::Value, page: &PageOverride| {
            if let Some(x) = page.box_seam {
                value["boxSeam"] = x.into();
            }
            if let Some(turns) = &page.turns
                && turns.spreads.iter().any(|s| *s != Default::default())
            {
                value["parkedSpreads"] = serde_json::json!(turns.spreads);
            }
        };
        remember(
            &mut pages["pageOverrideDefaults"],
            &o.page_override_defaults,
        );
        for (number, page) in &o.page_overrides {
            remember(&mut pages["overrides"][number.to_string()], page);
        }
        pages.to_string()
    }

    fn note_prefs_change(&mut self, before: &Options, delta: Option<&EditDelta>) {
        self.preparation = None;
        self.correction = delta.and_then(|edit| match edit.pages.as_slice() {
            [(page, _, _)] if edit.document.is_none() => Some(*page),
            _ => None,
        });
        self.checkpoint.take();
        let patch = preferences::GeneralPatch::diff(before, &self.options);
        let own = preferences::document_choices_differ(before, &self.options);
        self.document_dirty |= own;
        if own || !patch.is_empty() {
            self.pending_prefs_patch.merge_from(&patch);
            self.prefs_dirty += 1;
            self.prefs_retries = 0;
        }
    }

    fn invalidate_processed(&mut self) {
        if let Some(run) = &mut self.run {
            run.hide_receipts = true;
        } else {
            self.processed_pages.clear();
        }
    }

    /// Changes the choices as one undoable edit. Returns whether anything changed.
    pub fn edit(&mut self, edit: impl FnOnce(&mut Options)) -> bool {
        let before = self.options.clone();
        edit(&mut self.options);
        // More zones than the engine takes would stop the run and make the saved entry unreadable.
        if !preferences::zones_within_limits(&self.options)
            && preferences::zones_within_limits(&before)
        {
            self.options = before;
            return false;
        }
        let Some(delta) = EditDelta::from_pair(&before, &self.options) else {
            return false;
        };
        if before.match_page_size != self.options.match_page_size
            || before.crop != self.options.crop
        {
            self.acknowledged_size_keys.clear();
        }
        self.note_prefs_change(&before, Some(&delta));
        self.invalidate_processed();
        self.undo.push(delta);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.revision = self.revision.wrapping_add(1);
        self.rebuild_size_warnings();
        true
    }

    pub fn can_undo(&self) -> bool {
        self.undo.iter().any(EditDelta::is_seen)
    }

    pub fn can_redo(&self) -> bool {
        self.redo.iter().any(EditDelta::is_seen)
    }

    pub fn undo(&mut self) -> bool {
        if !self.can_undo() {
            return false;
        }
        let before = self.options.clone();
        // Edits of pages that are gone go along with the one the reader sees undone.
        while let Some(delta) = self.undo.pop() {
            delta.undo(&mut self.options, &mut self.gone);
            let seen = delta.is_seen();
            self.redo.push(delta);
            if seen {
                break;
            }
        }
        self.note_prefs_change(
            &before,
            EditDelta::from_pair(&before, &self.options).as_ref(),
        );
        self.invalidate_processed();
        self.revision = self.revision.wrapping_add(1);
        self.rebuild_size_warnings();
        true
    }

    pub fn redo(&mut self) -> bool {
        if !self.can_redo() {
            return false;
        }
        let before = self.options.clone();
        let mut done = false;
        // So do those that followed it.
        while let Some(delta) = self.redo.pop_if(|next| !done || !next.is_seen()) {
            delta.redo(&mut self.options, &mut self.gone);
            done |= delta.is_seen();
            self.undo.push(delta);
        }
        self.note_prefs_change(
            &before,
            EditDelta::from_pair(&before, &self.options).as_ref(),
        );
        self.invalidate_processed();
        self.revision = self.revision.wrapping_add(1);
        self.rebuild_size_warnings();
        true
    }

    /// Clears in-memory undo/redo history while keeping the current choices.
    pub fn forget_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    /// Whether the document's own choices may still arrive, in this load or in a later one.
    pub fn awaits_choices(&self) -> bool {
        self.load_state != LoadState::Loaded || self.choices_due.is_some()
    }

    /// Moves the choices and their history to the pages after a change. Returns what choices that arrive
    /// later need to follow it; empty once they have arrived.
    pub fn moved(&mut self, map: &PageMap, checkpoint: Option<u64>) -> Carried {
        self.checkpoint.take();
        let became = map.invert();
        let mut carry = Carry::new(map);
        if let Some(key) = checkpoint {
            if let Some(at) = self.left.iter().position(|(left, _)| *left == key) {
                carry.returning = self.left.remove(at).1;
            }
            carry.leaving = self.leaving(map, &became);
        }
        let (before, gone) = (self.options.clone(), self.gone.clone());
        carry.apply_live(&mut self.options, &mut self.gone);
        carry.steps(&mut self.undo, &became, before.clone(), gone.clone(), true);
        carry.steps(&mut self.redo, &became, before, gone, false);
        let carried = if self.awaits_choices() {
            Carried {
                returning: carry.returning.clone(),
                leaving: carry.leaving.clone(),
            }
        } else {
            Carried::default()
        };
        if let Some(key) = checkpoint
            && !carry.leaving.is_empty()
        {
            self.left.push((key, carry.leaving));
            if self.left.len() > OPERATIONS_KEPT {
                let (_, forgotten) = self.left.remove(0);
                self.forget(&forgotten.into_values().collect());
            }
        }
        self.invalidate_processed();
        self.matched_size_reviews.clear();
        self.acknowledged_size_keys.clear();
        self.revision = self.revision.wrapping_add(1);
        self.rebuild_size_warnings();
        carried
    }

    /// Ids for the pages that `map` takes away, and for those it draws anew if anything was ever placed on
    /// them by coordinates. `became` is its inverse. Choices that still have to arrive may be different
    /// for each page.
    fn leaving(&mut self, map: &PageMap, became: &PageMap) -> BTreeMap<u32, u64> {
        let awaits = self.awaits_choices();
        let placed = |choice: &PageOverride| {
            !choice.same_geometry(&PageOverride {
                rotation_degrees: choice.rotation_degrees,
                ..PageOverride::default()
            })
        };
        let edits = || self.undo.iter().chain(&self.redo);
        // The pages with an entry of their own in any step, and whether one places something.
        let mut own: BTreeMap<u32, bool> = BTreeMap::new();
        let entries = edits().flat_map(|edit| {
            edit.pages
                .iter()
                .flat_map(|(page, before, after)| [(page, before), (page, after)])
                .filter_map(|(page, choice)| Some((page, choice.as_ref()?)))
        });
        for (page, choice) in self.options.page_overrides.iter().chain(entries) {
            *own.entry(*page).or_default() |= placed(choice);
        }
        let all = edits()
            .filter_map(|edit| edit.document.as_ref())
            .flat_map(|(before, after)| [before, after])
            .chain([&self.options])
            .any(|options| placed(&options.page_override_defaults))
            || awaits;
        let mut next = self.next_gone;
        let mut fresh = || {
            next += 1;
            next
        };
        let mut shared = None;
        let leaving = (1u32..)
            .zip(became.slots())
            .filter(|(old, slot)| match slot {
                Slot::Inserted => true,
                Slot::From(page) => {
                    map.redrawn(*page) && (all || own.get(old).is_some_and(|placed| *placed))
                }
            })
            .map(|(old, _)| {
                let id = if awaits || own.contains_key(&old) {
                    fresh()
                } else {
                    *shared.get_or_insert_with(&mut fresh)
                };
                (old, id)
            })
            .collect();
        self.next_gone = next;
        leaving
    }

    /// Drops what the pages with these ids had, for good.
    fn forget(&mut self, ids: &BTreeSet<u64>) {
        self.gone.retain(|id, _| !ids.contains(id));
        for stack in [&mut self.undo, &mut self.redo] {
            for delta in stack.iter_mut() {
                delta.gone.retain(|(id, ..)| !ids.contains(id));
            }
            stack.retain(|delta| delta.is_seen() || !delta.gone.is_empty());
        }
    }

    /// Merges the stored choices that finished loading with any edits made to `base` meanwhile, and
    /// rebases the in-memory undo/redo deltas so Undo returns to the loaded choices instead of
    /// defaults. `gone` is what they have for the pages that are gone.
    pub fn apply_loaded(&mut self, base: &Options, loaded: Options, gone: &Gone) {
        self.checkpoint.take();
        self.options = preferences::merge_edits(base, &loaded, &self.options);
        for (id, choice) in &mut self.gone {
            merge_gone(base, gone, *id, choice);
        }
        for delta in self.undo.iter_mut().chain(&mut self.redo) {
            delta.rebase_on_loaded(base, &loaded, gone);
        }
        self.revision = self.revision.wrapping_add(1);
        self.rebuild_size_warnings();
    }

    /// Whether there are edits that have not reached disk yet and the store loaded cleanly.
    pub fn has_pending_prefs(&self) -> bool {
        self.load_state == LoadState::Loaded && self.prefs_dirty > self.prefs_saved
    }

    pub fn settle_prefs_flushes(&mut self, written: bool) {
        for waiter in self.prefs_flushes.drain(..) {
            let _ = waiter.send(written);
        }
    }

    /// The records measured on the document's bytes of `generation` for `options`, if any.
    pub fn records_for(&self, generation: u64, options: &Options) -> Option<&Arc<Records>> {
        self.records.as_ref().filter(|records| {
            records.basis.generation == generation
                && records.detection == options.detection_signature()
        })
    }

    /// The records measured on the document's bytes of `generation` for the current choices, if any.
    pub fn current(&self, generation: u64) -> Option<&Arc<Records>> {
        self.records_for(generation, &self.options)
    }

    /// The options detection should measure for `generation`: a queued run's frozen settings while
    /// one is waiting, otherwise the live review options.
    pub fn detection_options(&self, generation: u64) -> &Options {
        self.queued_run
            .as_ref()
            .filter(|queued| queued.basis.generation == generation)
            .map_or(&self.options, |queued| &queued.options)
    }

    /// How detection for `generation` and the current choices ended without records, if it did.
    pub fn ended(&self, generation: u64) -> Option<&Ended> {
        self.ended
            .as_ref()
            .filter(|(basis, signature, _)| {
                basis.generation == generation && *signature == self.options.detection_signature()
            })
            .map(|(_, _, ended)| ended)
    }

    /// Whether detection should start for `generation`: no records fit, none runs for it, and it did
    /// not end for it already. A detection for anything else is stopped by `begin`.
    pub fn wants_detection(&self, generation: u64) -> bool {
        if self.unwatched && self.queued_run.is_none() {
            return false;
        }
        let signature = self.detection_options(generation).detection_signature();
        self.records.as_ref().is_none_or(|records| {
            records.basis.generation != generation || records.detection != signature
        }) && self
            .ended
            .as_ref()
            .is_none_or(|(basis, sig, _)| basis.generation != generation || *sig != signature)
            && !self
                .detecting
                .as_ref()
                .is_some_and(|d| d.basis.generation == generation && d.detection == signature)
    }

    /// Monotonic revision of choices, detection records/end state, and size warnings.
    pub fn state_revision(&self) -> u64 {
        self.revision
    }

    /// Identity of the currently stored detection records, or `0` when none are stored.
    pub fn records_ptr(&self) -> usize {
        self.records
            .as_ref()
            .map_or(0, |records| Arc::as_ptr(records) as usize)
    }

    /// Identity of the active size-warning projection for `generation`, or `0` when stale.
    pub fn size_warnings_ptr(&self, generation: u64) -> usize {
        if self.size_review_generation == generation {
            Arc::as_ptr(&self.size_warnings) as usize
        } else {
            0
        }
    }

    /// Starts tracking a detection of `basis` for the target choices; a running one is stopped.
    pub fn begin(&mut self, basis: Basis, total: u32) -> &Detecting {
        self.stop();
        self.expire_queued_run(basis.generation);
        self.serial += 1;
        self.ended = None;
        self.revision = self.revision.wrapping_add(1);
        self.plan_checking(0, total);
        let detection = self
            .detection_options(basis.generation)
            .detection_signature();
        self.detecting.insert(Detecting {
            serial: self.serial,
            basis,
            detection,
            stop: Stop::default(),
            done: 0,
            total,
            estimate: Default::default(),
        })
    }

    /// Progress of detection `serial`; another one's is ignored.
    pub fn progress(&mut self, serial: u64, done: u32, total: u32) -> bool {
        match &mut self.detecting {
            Some(d) if d.serial == serial => {
                (d.done, d.total) = (done, total);
                d.estimate.observe(done, total);
                if self.queued_run.is_some() {
                    let before = self.checked_before.min(total);
                    Filled::reach(
                        &mut self.filled.checked,
                        done.saturating_sub(before),
                        total - before,
                    );
                }
                true
            }
            _ => false,
        }
    }

    /// How full the bar of the queued or running cleanup is.
    pub fn run_filled(&self) -> f32 {
        self.filled.now()
    }

    /// A workspace shows the review.
    pub fn enter(&mut self) {
        self.unwatched = false;
    }

    /// The last workspace showing the review closed. A detection nobody asked a cleanup of stops and
    /// is forgotten, so the next workspace starts one again. Returns whether it stopped one.
    pub fn leave(&mut self) -> bool {
        self.unwatched = true;
        self.preparation = None;
        if self.queued_run.is_some() {
            return false;
        }
        self.stop();
        self.detecting.take().is_some()
    }

    /// Detection `serial` ended. Only the one running now settles; an earlier one's result is dropped.
    pub fn settle(&mut self, serial: u64, result: Result<Records, Ended>) -> bool {
        if self.detecting.as_ref().is_none_or(|d| d.serial != serial) {
            return false;
        }
        let detecting = self.detecting.take().expect("checked above");
        match result {
            Ok(records) => {
                if let Some((signature, review)) = records.matched_size() {
                    self.insert_matched_size_review(records.basis.generation, signature, review);
                }
                if records.basis.same_bytes(&detecting.basis) {
                    Self::measure_folds(&mut self.options, &records);
                    self.checkpoint.take();
                }
                self.records = Some(Arc::new(records));
                self.revision = self.revision.wrapping_add(1);
                self.rebuild_size_warnings();
            }
            Err(ended) => {
                self.ended = Some((detecting.basis, detecting.detection, ended));
                self.revision = self.revision.wrapping_add(1);
            }
        }
        true
    }

    /// Reset or Undo can make an earlier detection current again without starting another job.
    pub fn reuse_folds(&mut self, generation: u64) {
        if let Some(records) = &self.records
            && records.basis.generation == generation
        {
            Self::measure_folds(&mut self.options, records);
        }
    }

    pub(crate) fn measure_folds(options: &mut Options, records: &Records) {
        if !options.crop || records.detection != options.detection_signature() {
            return;
        }
        let mode = options.layout_mode;
        let fold = |page: &PageOverride, record: &super::job::PageRecord| {
            if record.rotation != page.rotation_degrees
                || !super::findings::uses_halves(mode, page, Some(record), false)
            {
                return None;
            }
            page.manual_split
                .map(|s| s.x_normalized)
                .or(record.cut)
                .filter(|x| *x > 0.0 && *x < 1.0)
        };
        if options.page_override_defaults.waiting_for_fold() {
            for record in &records.pages {
                if let Some(cut) = fold(options.page_ref(record.page), record) {
                    options.edit_page(record.page, |page| page.measured_fold(cut));
                }
            }
        } else {
            for (&number, page) in &mut options.page_overrides {
                if let Some(cut) = records.page(number).and_then(|record| fold(page, record)) {
                    page.measured_fold(cut);
                }
            }
        }
    }

    fn insert_matched_size_review(
        &mut self,
        generation: u64,
        signature: String,
        review: MatchedSizeReview,
    ) {
        if !review.settled {
            return;
        }
        if self.size_review_generation != generation {
            self.size_review_generation = generation;
            self.matched_size_reviews.clear();
        }
        if let Some(idx) = self
            .matched_size_reviews
            .iter()
            .position(|(sig, _)| *sig == signature)
        {
            self.matched_size_reviews.remove(idx);
        }
        self.matched_size_reviews.push((signature, review));
        while self.matched_size_reviews.len() > MATCHED_SIZE_REVIEWS_KEPT {
            self.matched_size_reviews.remove(0);
        }
    }

    fn rebuild_size_warnings(&mut self) -> bool {
        let next = if !self.options.match_page_size {
            SizeWarnings::default()
        } else {
            let sig = matched_size_signature(&self.options);
            let review = if let Some(index) = self
                .matched_size_reviews
                .iter()
                .position(|(s, _)| *s == sig)
            {
                // Undo can bring back a cached measurement. Keep the last one shown at the end.
                self.matched_size_reviews[index..].rotate_left(1);
                self.matched_size_reviews.last().map(|(_, review)| review)
            } else {
                None
            };
            SizeWarnings::build(review, &self.options, &self.acknowledged_size_keys)
        };
        if next == *self.size_warnings {
            return false;
        }
        self.size_warnings = Arc::new(next);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Records a settled matched-size review from a conversion for `generation` and
    /// `signature`, refreshing the shared warning projection only when the measurement changed.
    pub fn record_matched_size_review(
        &mut self,
        generation: u64,
        signature: String,
        review: MatchedSizeReview,
    ) -> bool {
        if !review.settled {
            return false;
        }
        if self.size_review_generation == generation
            && self
                .matched_size_reviews
                .iter()
                .any(|(sig, existing)| *sig == signature && *existing == review)
        {
            return false;
        }
        let gen_changed = self.size_review_generation != generation;
        self.insert_matched_size_review(generation, signature, review);
        let warnings_changed = self.rebuild_size_warnings();
        if gen_changed && !warnings_changed {
            self.revision = self.revision.wrapping_add(1);
        }
        true
    }

    /// Whether `generation` has a settled matched-size review matching the current options.
    pub fn has_settled_matched_size(&self, generation: u64) -> bool {
        self.options.match_page_size
            && self.size_review_generation == generation
            && self
                .size_warnings
                .review
                .as_ref()
                .is_some_and(|review| review.settled)
    }

    /// Borrowed size warnings for `generation` without allocating when stale.
    pub fn size_warnings_ref(&self, generation: u64) -> Option<&SizeWarnings> {
        (self.size_review_generation == generation).then_some(self.size_warnings.as_ref())
    }

    /// Only the dimensions in Settings keep the last measurement while a crop is measured.
    /// Findings and acknowledgements always require the current signature.
    pub fn displayed_size(&self, generation: u64) -> Option<&MatchedSizeReview> {
        if !self.options.match_page_size || self.size_review_generation != generation {
            return None;
        }
        self.matched_size_reviews.last().map(|(_, review)| review)
    }

    /// Cached page-indexed size warnings for `generation` and the current options.
    pub fn size_warnings(&self, generation: u64) -> Arc<SizeWarnings> {
        if self.size_review_generation == generation {
            self.size_warnings.clone()
        } else {
            Arc::new(SizeWarnings::default())
        }
    }

    pub fn queue_run(&mut self, queued: QueuedRun) {
        self.queued_run = Some(queued);
        self.ran = None;
        if let Some((done, total)) = self.detecting.as_ref().map(|d| (d.done, d.total)) {
            self.plan_checking(done, total);
        }
    }

    /// Gives the pages left to check their part of the queued cleanup's bar.
    fn plan_checking(&mut self, done: u32, total: u32) {
        self.checked_before = done;
        if self.filled.checking == 0.0
            && let Some(queued) = &self.queued_run
        {
            let pages = queued.pages.as_ref().map_or(total, |p| p.len() as u32);
            let checking = total.saturating_sub(done) as f32;
            let page = if self.options.preserve_original_quality {
                1.0
            } else {
                CLEANING
            };
            let cleaning = page * pages.max(1) as f32;
            self.filled.checking = checking / (checking + cleaning);
        }
    }

    /// Whether choices saved for this document may still arrive. A cleanup started now would not
    /// know them. A failed load ends the wait.
    pub fn loading(&self) -> bool {
        self.load_state == LoadState::Loading
            || (self.load_state == LoadState::Loaded && self.choices_due.is_some())
    }

    pub fn has_queued_run(&self) -> bool {
        self.queued_run.is_some()
    }

    pub fn cancel_queued_run(&mut self) -> bool {
        self.queued_run.take().is_some()
    }

    /// Records a cleanup outcome with a fresh identity serial.
    pub fn set_ran(&mut self, end: RunEnd) {
        self.ran = Some(end);
        self.ran_serial = self.ran_serial.wrapping_add(1);
    }

    /// Returns `(serial, key, detail)` if the recorded cleanup outcome is a failure.
    pub fn ran_failure(&self) -> Option<(u64, &'static str, Option<&str>)> {
        match &self.ran {
            Some(RunEnd::Failed(key, detail)) => Some((self.ran_serial, *key, detail.as_deref())),
            _ => None,
        }
    }

    /// Dismisses the recorded run failure only when it still matches `(serial, key)`.
    pub fn dismiss_failed_run(&mut self, serial: u64, key: &'static str) -> bool {
        if self.ran_serial == serial && matches!(self.ran, Some(RunEnd::Failed(k, _)) if k == key) {
            self.ran = None;
            self.ran_serial = self.ran_serial.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Drops a queued cleanup whose admitted bytes were superseded by a newer generation,
    /// releasing its read lease immediately and recording the changed-source refusal.
    pub fn expire_queued_run(&mut self, generation: u64) -> bool {
        if self
            .queued_run
            .as_ref()
            .is_some_and(|queued| queued.basis.generation != generation)
        {
            self.queued_run = None;
            self.set_ran(RunEnd::Failed("scanCleanup.documentChangedBeforeRun", None));
            return true;
        }
        false
    }

    /// Acknowledges `page`'s current measured matched-size outlier(s) ("Keep this size").
    pub fn acknowledge_size_page(&mut self, generation: u64, page: u32) -> bool {
        let warnings = self.size_warnings(generation);
        let Some(review) = warnings.review.as_ref() else {
            return false;
        };
        let mut changed = false;
        for entry in review.entries.iter().filter(|e| e.page == page) {
            changed |= self
                .acknowledged_size_keys
                .insert(size_outlier_key(entry, review));
        }
        if changed {
            self.rebuild_size_warnings();
        }
        changed
    }

    /// Stops the running detection. It settles as stopped, so it waits to be asked again.
    pub fn stop(&mut self) {
        if let Some(d) = &self.detecting {
            d.stop.stop();
        }
    }

    /// Stops detection and any cleanup: the document's last view closed.
    pub fn stop_all(&mut self) {
        self.preparation = None;
        self.stop();
        self.stop_run();
    }

    /// The number of a cleanup that was just accepted. It names that run, queued or started.
    pub fn admit_run(&mut self) -> u64 {
        self.serial += 1;
        self.filled = Filled::default();
        self.serial
    }

    #[cfg(test)]
    pub fn begin_run(&mut self, pages: Vec<u32>, options: Options) -> &Running {
        let serial = self.admit_run();
        self.begin_admitted_run(serial, pages, options)
    }

    /// Starts tracking the admitted cleanup `serial` of `pages` with its frozen `options`.
    pub fn begin_admitted_run(
        &mut self,
        serial: u64,
        pages: Vec<u32>,
        options: Options,
    ) -> &Running {
        self.queued_run = None;
        self.filled.checked = 1.0;
        if options.preserve_original_quality {
            self.filled.measuring = MEASURING;
        }
        self.ran = None;
        self.processed_pages.clear();
        let total = pages.len() as u32;
        self.run.insert(Running {
            serial,
            stop: Stop::default(),
            done: 0,
            total,
            estimate: Default::default(),
            pages,
            phase: if options.preserve_original_quality {
                RunPhase::Analyzing
            } else {
                RunPhase::Converting
            },
            hide_receipts: false,
            options,
        })
    }

    pub fn run_progress(&mut self, serial: u64, progress: &crate::engine::Progress) -> bool {
        let Some(run) = self
            .run
            .as_mut()
            .filter(|r| r.serial == serial && !r.stop.stopped())
        else {
            return false;
        };
        (run.done, run.total) = (progress.completed, progress.total);
        run.phase = match progress.phase.as_deref() {
            Some("copying") => RunPhase::Copying,
            Some("converting") => RunPhase::Converting,
            _ => RunPhase::Analyzing,
        };
        if run.copying() {
            // Bytes count toward the bar, never toward pages or their estimated time.
            Filled::reach(self.filled.copied.get_or_insert(0.0), run.done, run.total);
            return true;
        }
        let converting = run.phase == RunPhase::Converting;
        let part = if converting {
            &mut self.filled.converted
        } else {
            &mut self.filled.measured
        };
        // After its last page the engine reports the same count without a page: the file is put
        // together and only has to be written.
        if converting && *part == 1.0 && progress.page.is_none() {
            self.filled.finished = 0.5;
        } else {
            Filled::reach(part, run.done, run.total);
        }
        run.estimate
            .observe(usize::from(converting), run.done, run.total);
        if converting
            && let Some(page) = progress.page
            && run.pages.binary_search(&page).is_ok()
        {
            run.hide_receipts = false;
            if !self.processed_pages.contains(&page) {
                #[cfg(test)]
                {
                    self.mark_attempts += 1;
                }
                self.processed_pages.insert(page);
            }
        }
        true
    }

    /// The engine's completed result survives a late Stop.
    pub fn end_run(&mut self, serial: u64, end: RunEnd) -> bool {
        if self.run.as_ref().is_none_or(|run| run.serial != serial) {
            return false;
        }
        self.run = None;
        if matches!(end, RunEnd::Opened(_)) {
            self.filled.finished = 1.0;
        } else {
            self.processed_pages.clear();
        }
        self.set_ran(end);
        true
    }

    /// Honest per-page detection/cleanup progress state for the thumbnail rail (PR-S14).
    pub fn page_run_state(&self, page: u32, excluded: bool) -> PageRunState {
        if excluded {
            return PageRunState::Idle;
        }
        if self.run.as_ref().is_none_or(|run| !run.hide_receipts)
            && self.processed_pages.contains(&page)
        {
            return PageRunState::Processed;
        }
        if let Some(run) = &self.run {
            if run.phase == RunPhase::Converting && run.pages.get(run.done as usize) == Some(&page)
            {
                return PageRunState::Processing;
            }
            return PageRunState::Idle;
        }
        if let Some(detecting) = &self.detecting
            && detecting.done < detecting.total
            && page == detecting.done + 1
        {
            return PageRunState::Detecting;
        }
        PageRunState::Idle
    }

    pub fn stop_run(&mut self) {
        self.queued_run = None;
        if let Some(run) = &self.run {
            run.stop.stop();
        }
    }

    /// Asks detection to run again for the current choices after it was stopped or failed,
    /// detaching any still-exiting cancelled detection so a new request starts fresh.
    pub fn retry(&mut self) {
        self.ended = None;
        if self.detecting.as_ref().is_some_and(|d| d.stop.stopped()) {
            self.detecting = None;
        }
        self.revision = self.revision.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::settings::{LayoutMode, Rect};
    use std::path::PathBuf;

    #[test]
    fn turn_restore_reset_uses_the_automatic_fold_even_when_detection_is_late() {
        use crate::scan::{
            job::{Layout, PageRecord},
            settings::Split,
        };
        // The stale 0.40 fold used to move the physical crop to 0.55–0.75.
        for (late, cached) in [(false, false), (true, false), (false, true)] {
            let mut review = Review::default();
            let dir = tempfile::tempdir().unwrap();
            let detect = |review: &mut Review, rotation, cut| {
                let serial = review.begin(basis(1), 1).serial;
                let record = PageRecord {
                    page: 1,
                    layout: Layout::Spread,
                    confidence: 0.95,
                    recommended: None,
                    reason: None,
                    rotation,
                    content: Default::default(),
                    cut: Some(cut),
                    conflict: false,
                    cohort_conflict: None,
                    decision_basis: None,
                    text_axis_sideways: false,
                    suggested_keep_half: None,
                    alternate_view: None,
                };
                let records = Records::for_test(
                    dir.path(),
                    basis(1),
                    review.options.detection_signature(),
                    vec![record],
                );
                assert!(review.settle(serial, Ok(records)));
            };
            detect(&mut review, 0, 0.6);
            review.edit(|o| {
                o.edit_page(1, |p| {
                    p.manual_split = Some(Split {
                        rotation_degrees: 0,
                        x_normalized: 0.4,
                    });
                })
            });
            if !cached {
                detect(&mut review, 0, 0.4);
            }
            review.edit(|o| {
                o.edit_page(1, |p| {
                    p.box_seam = Some(0.4);
                    p.manual_content_boxes.left = Some(Rect {
                        rotation_degrees: 0,
                        x_normalized: 0.05,
                        y_normalized: 0.1,
                        width_normalized: 0.2,
                        height_normalized: 0.8,
                    });
                })
            });
            review.edit(|o| o.edit_page(1, |p| p.manual_split = None));
            if cached {
                review.reuse_folds(1);
            } else if !late {
                detect(&mut review, 0, 0.6);
            }
            review.edit(|o| o.edit_page(1, |p| p.rotate_to(180)));
            if late {
                assert!(review.options.page(1).manual_content_boxes.right.is_none());
                detect(&mut review, 180, 0.4);
            }
            let crop = review.options.page(1).manual_content_boxes.right.unwrap();
            assert!((0.4 + crop.x_normalized - 0.75).abs() < 1e-12);
            assert!((0.4 + crop.x_normalized + crop.width_normalized - 0.95).abs() < 1e-12);
        }
    }

    #[test]
    fn turn_restore_one_damaged_axis_keeps_the_other_axis_and_active_pages() {
        let mut review = parked_leaf();
        review.edit(|o| o.edit_page(2, |p| p.excluded = true));
        let mut value: serde_json::Value =
            serde_json::from_str(&review.checkpoint().unwrap()).unwrap();
        // One bad optional axis used to discard the whole checkpoint.
        for damaged in [
            serde_json::json!("broken"),
            serde_json::json!({"xNormalized":2.0,"rotationDegrees":180}),
        ] {
            value["overrides"]["1"]["parkedSpreads"][2]["split"] = damaged;
            let restored = preferences::Saved::pages(&value, Options::default()).unwrap();
            assert!(restored.page(2).excluded);
            let mut page = restored.page(1);
            assert_eq!(page.rotation_degrees, 90);
            page.rotate_to(0);
            assert_eq!(page.manual_split.unwrap().x_normalized, 0.4);
            assert_eq!(page.manual_content_boxes.left.unwrap().x_normalized, 0.05);
        }
    }

    fn parked_leaf() -> Review {
        use crate::scan::settings::{PageLayout, Split};
        let mut review = Review::default();
        review.edit(|o| {
            o.edit_page(1, |p| {
                p.layout_override = PageLayout::KeepLeft;
                p.manual_split = Some(Split {
                    x_normalized: 0.4,
                    rotation_degrees: 0,
                });
                p.manual_content_boxes.left = Some(Rect {
                    rotation_degrees: 0,
                    x_normalized: 0.05,
                    y_normalized: 0.1,
                    width_normalized: 0.2,
                    height_normalized: 0.8,
                });
                p.rotate_to(90);
            })
        });
        review
    }

    #[test]
    fn turn_restore_explicit_layout_supersedes_only_the_kept_side() {
        use crate::scan::{
            findings::{FindingAnswer, apply_override_answer},
            settings::PageLayout,
        };
        let mut page = parked_leaf().options.page(1);
        assert!(apply_override_answer(
            FindingAnswer::Spread,
            None,
            &mut page
        ));
        page.rotate_to(0);
        assert_eq!(page.layout_override, PageLayout::Spread);
        assert_eq!(page.manual_split.unwrap().x_normalized, 0.4);
        assert_eq!(page.manual_content_boxes.left.unwrap().x_normalized, 0.05);
    }

    #[test]
    fn turn_restore_parked_leaf_survives_restart() {
        use crate::scan::settings::PageLayout;
        let review = parked_leaf();
        let value = serde_json::from_str(&review.checkpoint().unwrap()).unwrap();
        let restored = preferences::Saved::pages(&value, Options::default()).unwrap();
        assert!(
            !restored
                .engine_settings()
                .to_string()
                .contains("parkedSpreads")
        );
        let mut page = restored.page(1);
        page.rotate_to(0);
        assert_eq!(page.layout_override, PageLayout::KeepLeft);
        assert_eq!(page.manual_split.unwrap().x_normalized, 0.4);
        assert_eq!(page.manual_content_boxes.left.unwrap().x_normalized, 0.05);
    }

    #[test]
    fn turn_restore_uses_the_measured_seam_only_in_the_checkpoint() {
        let mut review = Review::default();
        review.edit(|options| {
            options.edit_page(2, |p| {
                p.box_seam = Some(0.4);
                p.manual_content_boxes.left = Some(Rect {
                    rotation_degrees: 0,
                    x_normalized: 0.05,
                    y_normalized: 0.1,
                    width_normalized: 0.2,
                    height_normalized: 0.8,
                });
            })
        });
        let value = serde_json::from_str(&review.checkpoint().unwrap()).unwrap();
        let restored = preferences::Saved::pages(&value, Options::default()).unwrap();
        let mut page = restored.page(2);
        page.rotate_to(180);
        assert!((page.manual_content_boxes.right.unwrap().x_normalized - 0.15).abs() < 1e-12);
        assert!(!restored.engine_settings().to_string().contains("boxSeam"));
        page.rotate_to(0);
        assert_eq!(page, review.options.page(2));
    }

    #[test]
    fn turn_restore_survives_rebase_undo_and_redo() {
        use crate::scan::settings::Split;
        let mut review = Review::default();
        let cut = Split {
            x_normalized: 0.37,
            rotation_degrees: 0,
        };
        review.edit(|o| {
            o.edit_page(1, |p| {
                p.manual_split = Some(cut);
                p.box_seam = Some(0.37);
            })
        });
        review.edit(|o| o.edit_page(1, |p| p.rotate_to(90)));
        review.apply_loaded(&Options::default(), Options::default(), &Gone::new());
        for redo in [false, true] {
            if redo {
                assert!(review.undo());
                assert_eq!(review.options.page(1).box_seam, Some(0.37));
                assert!(review.redo());
            }
            let mut page = review.options.page(1);
            page.rotate_to(0);
            assert_eq!(page.manual_split, Some(cut));
            assert_eq!(page.box_seam, Some(0.37));
        }
    }

    fn basis(generation: u64) -> Basis {
        Basis {
            input: PathBuf::from("/home/example/scan.pdf"),
            generation,
            file_revision: None,
            copy_of: None,
        }
    }

    #[test]
    fn the_ocr_offer_follows_moved_pages_and_returns_with_their_undo() {
        let mut offer = OcrOffer::new(1);
        offer.cover(1, [2, 3]);
        assert!(offer.stands(3), "page 1 is left");
        offer.revised(2, Some(&PageMap::delete(3, &[0]).unwrap()));
        assert!(!offer.stands(2), "the page without text is gone");
        offer.revised(1, None);
        assert!(offer.stands(3));
        // A Save writes a new revision of the same pages.
        offer.revised(3, None);
        offer.cover(3, [1]);
        assert!(!offer.stands(3));
    }

    #[test]
    fn edits_undo_and_redo_and_a_no_op_is_no_edit() {
        let mut review = Review::default();
        assert!(!review.edit(|options| options.crop = true));
        assert!(review.edit(|options| options.crop = false));
        assert!(review.edit(|options| options.layout_mode = LayoutMode::ForceSingle));
        assert!(review.undo());
        assert_eq!(review.options.layout_mode, LayoutMode::Auto);
        assert!(!review.options.crop);
        assert!(review.redo());
        assert_eq!(review.options.layout_mode, LayoutMode::ForceSingle);
        assert!(review.undo() && review.undo() && !review.undo());
        assert_eq!(review.options, Options::default());
        review.edit(|options| options.thickness = 2);
        assert!(!review.can_redo(), "a new edit drops the redo");
        review.forget_history();
        assert!(!review.can_undo());
        assert_eq!(review.options.thickness, 2, "closing keeps the choices");
    }

    #[test]
    fn a_detection_asked_for_earlier_never_settles() {
        let mut review = Review::default();
        assert!(review.wants_detection(0));
        let first = review.begin(basis(0), 3).serial;
        let first_stop = review.detecting.as_ref().unwrap().stop.clone();
        assert!(!review.wants_detection(0), "one runs for it");
        review.edit(|options| options.layout_mode = LayoutMode::ForceTwoPage);
        assert!(review.wants_detection(0), "the choices moved on");
        let second = review.begin(basis(0), 3).serial;
        assert!(first_stop.stopped(), "the stale one is stopped");
        assert!(!review.progress(first, 1, 3));
        assert!(
            !review.settle(first, Err(Ended::Failed("late".into()))),
            "a stale end is dropped"
        );
        assert!(review.detecting.is_some());
        assert!(review.settle(second, Err(Ended::Stopped)));
        assert_eq!(review.ended(0), Some(&Ended::Stopped));
        assert!(!review.wants_detection(0), "a stop waits to be asked");
        assert!(review.wants_detection(1), "other bytes are measured again");
        review.retry();
        assert!(review.wants_detection(0));
    }

    fn progress_of(phase: &str, completed: u32, total: u32) -> crate::engine::Progress {
        crate::engine::Progress {
            phase: Some(phase.into()),
            ..converted(completed, total, completed)
        }
    }

    #[test]
    fn copying_advances_the_bar_and_leaves_the_pages_to_follow() {
        for lossless in [false, true] {
            let mut review = Review::default();
            review.options.preserve_original_quality = lossless;
            let serial = review
                .begin_run((1..=10).collect(), review.options.clone())
                .serial;
            let mut filled = 0.0;
            for done in [50, 100] {
                let mut progress = progress_of("copying", done, 100);
                progress.page = None;
                assert!(review.run_progress(serial, &progress));
                assert!(review.run_filled() > filled);
                filled = review.run_filled();
            }
            assert!(filled < 0.5, "the pages still need cleaning");
            let phase = if lossless { "analyzing" } else { "converting" };
            assert!(review.run_progress(serial, &progress_of(phase, 0, 10)));
            assert_eq!(review.run_filled(), filled);
            assert!(review.run_progress(serial, &progress_of(phase, 5, 10)));
            assert!(review.run_filled() > filled);
        }
    }

    #[test]
    fn the_bar_of_an_asked_for_cleanup_never_goes_back() {
        for lossless in [false, true] {
            let mut review = Review::default();
            review.options.preserve_original_quality = lossless;
            let detecting = review.begin(basis(1), 10).serial;
            assert!(review.progress(detecting, 4, 10));
            assert_eq!(review.run_filled(), 0.0, "checking fills no bar by itself");
            let serial = review.admit_run();
            let mut seen = vec![review.run_filled()];
            review.begin_admitted_run(serial, (1..=10).collect(), review.options.clone());
            for (phase, done) in [
                ("analyzing", 0),
                ("analyzing", 5),
                ("analyzing", 10),
                ("converting", 0),
                ("converting", 5),
                ("converting", 10),
            ] {
                review.run_progress(serial, &progress_of(phase, done, 10));
                seen.push(review.run_filled());
            }
            assert!(seen.is_sorted(), "{lossless}: {seen:?}");
            // With original images measuring is nearly the whole work, else there is none.
            assert_eq!(seen[3] > 0.9, lossless, "{seen:?}");
            assert!(
                *seen.last().unwrap() < 1.0,
                "the file is not written {seen:?}"
            );

            // The next cleanup starts at nothing again.
            review.end_run(serial, RunEnd::Stopped);
            review.admit_run();
            assert_eq!(review.run_filled(), 0.0);
        }
    }

    /// The bar after each event of a cleanup of `pages` pages, reported as the engine does: each
    /// window is measured, then converted, with counts for the whole run.
    fn filled_through(pages: u32, lossless: bool) -> Vec<f32> {
        const WINDOW: u32 = 1024;
        let mut review = Review::default();
        review.options.preserve_original_quality = lossless;
        let serial = review
            .begin_run((1..=pages).collect(), review.options.clone())
            .serial;
        let mut seen = vec![review.run_filled()];
        for from in (0..pages).step_by(WINDOW as usize) {
            let window = from + 1..=(from + WINDOW).min(pages);
            for phase in ["analyzing", "converting"] {
                if phase == "analyzing" && !lossless {
                    continue;
                }
                for done in window.clone() {
                    assert!(review.run_progress(serial, &progress_of(phase, done, pages)));
                    seen.push(review.run_filled());
                }
            }
        }
        // The file is put together, then written, then opened.
        assert_eq!(review.run.as_ref().unwrap().estimate.left(), None);
        let mut written = progress_of("converting", pages, pages);
        written.page = None;
        assert!(review.run_progress(serial, &written));
        assert_eq!(review.run.as_ref().unwrap().estimate.left(), None);
        seen.push(review.run_filled());
        assert!(review.end_run(serial, RunEnd::Opened(Default::default())));
        seen.push(review.run_filled());
        seen
    }

    #[test]
    fn the_bar_is_full_only_at_the_end_also_when_measuring_and_cleaning_take_turns() {
        for (pages, lossless) in [(10_000, true), (300, true), (10_000, false)] {
            let seen = filled_through(pages, lossless);
            assert!(seen.is_sorted(), "{pages} {lossless}: it goes back");
            let (last, before) = seen.split_last().unwrap();
            assert_eq!(*last, 1.0, "{pages} {lossless}");
            // Neither the last page nor the finished file fills it, and the reader sees both.
            let [.., page, written] = before else {
                unreachable!()
            };
            assert!((0.95..0.97).contains(page), "{pages} {lossless}: {page}");
            assert!((0.97..0.99).contains(written), "{written}");
            if pages > 1024 {
                // It keeps pace with the pages, so the last window is no long wait at a full bar.
                let half = seen[seen.len() / 2];
                assert!((0.25..0.6).contains(&half), "{pages} {lossless}: {half}");
                let late = seen[seen.len() - 1000];
                assert!((0.85..0.95).contains(&late), "{lossless}: {late}");
            }
        }
    }

    #[test]
    fn leaving_forgets_a_detection_nobody_asked_a_cleanup_of() {
        let mut review = Review::default();
        let detecting = review.begin(basis(1), 2);
        let (first, stop) = (detecting.serial, detecting.stop.clone());
        assert!(review.leave());
        assert!(stop.stopped() && review.detecting.is_none());
        // Its late end says nothing, and nothing starts while no workspace is open.
        assert!(!review.settle(first, Err(Ended::Stopped)));
        assert!(!review.wants_detection(1));
        review.enter();
        assert!(review.wants_detection(1), "the next workspace checks again");
    }

    #[test]
    fn a_crop_is_no_reason_to_measure_again() {
        let mut review = Review::default();
        review.begin(basis(0), 1);
        review.edit(|options| {
            options.edit_page(1, |page| {
                page.manual_content_boxes.full = Some(Rect {
                    rotation_degrees: 0,
                    x_normalized: 0.1,
                    y_normalized: 0.1,
                    width_normalized: 0.5,
                    height_normalized: 0.5,
                })
            })
        });
        assert!(!review.wants_detection(0));
    }

    #[test]
    fn sparse_undo_replays_only_pages_changed_by_that_edit() {
        let mut review = Review::default();
        assert!(review.edit(|o| o.edit_page(2, |p| p.rotate_to(90))));
        assert!(review.edit(|o| o.edit_pages([4, 5], |p| p.excluded = true)));
        // Simulate an external/other-view change to page 3 after the edit.
        review.options.edit_page(3, |p| {
            p.layout_override = super::super::settings::PageLayout::Spread
        });

        assert!(review.undo());
        assert!(
            !review.options.page(4).excluded && !review.options.page(5).excluded,
            "bulk edit on pages 4 and 5 is undone together"
        );
        assert_eq!(
            review.options.page(2).rotation_degrees,
            90,
            "earlier edit on page 2 stays"
        );
        assert_eq!(
            review.options.page(3).layout_override,
            super::super::settings::PageLayout::Spread,
            "untouched page 3 is not clobbered by undo"
        );

        assert!(review.redo());
        assert!(review.options.page(4).excluded && review.options.page(5).excluded);
        assert_eq!(
            review.options.page(3).layout_override,
            super::super::settings::PageLayout::Spread
        );
    }

    fn converted(completed: u32, total: u32, page: u32) -> crate::engine::Progress {
        crate::engine::Progress {
            completed,
            total,
            phase: Some("converting".into()),
            page: Some(page),
            input: None,
            pages: None,
        }
    }

    #[test]
    fn cleanup_progress_marks_only_new_pages_between_edits() {
        let mut review = Review::default();
        let pages: Vec<_> = (1..=64).map(|n| n * 2).collect();
        let serial = review.begin_run(pages.clone(), Options::default()).serial;
        for done in 1..=64 {
            assert!(review.run_progress(serial, &converted(done, 64, done * 2)));
            assert_eq!(
                review.page_run_state(done * 2, false),
                PageRunState::Processed
            );
        }
        assert!(review.run_progress(serial, &converted(64, 64, 128)));
        assert_eq!(review.mark_attempts, 64);
        assert!(review.edit(|o| o.crop = !o.crop));
        assert_eq!(review.page_run_state(2, false), PageRunState::Idle);
        assert!(review.run_progress(serial, &converted(64, 64, 128)));
        assert_eq!(review.processed_pages, pages.into_iter().collect());
        assert_eq!(review.mark_attempts, 64);
        assert!(review.undo());
        assert_eq!(review.page_run_state(2, false), PageRunState::Idle);
    }

    #[test]
    fn old_or_unnamed_receipts_cannot_mark_pages_in_a_new_run() {
        let mut review = Review::default();
        let old = review.begin_run(vec![1, 3, 4], Options::default()).serial;
        assert!(review.run_progress(old, &converted(2, 3, 3)));
        assert_eq!(review.page_run_state(1, false), PageRunState::Idle);
        assert_eq!(review.page_run_state(3, false), PageRunState::Processed);
        review.stop_run();
        assert!(!review.run_progress(old, &converted(3, 3, 4)));
        assert!(review.end_run(old, RunEnd::Opened(Summary::default())));
        assert!(matches!(review.ran, Some(RunEnd::Opened(_))));
        let new = review.begin_run(vec![1], Options::default()).serial;
        assert!(!review.run_progress(old, &converted(1, 1, 1)));
        assert!(review.run_progress(
            new,
            &crate::engine::Progress {
                completed: 1,
                total: 1,
                phase: Some("converting".into()),
                page: None,
                input: None,
                pages: None,
            }
        ));
        assert!(review.processed_pages.is_empty());
        assert!(review.run_progress(new, &converted(1, 1, 1)));
        assert_eq!(review.page_run_state(1, false), PageRunState::Processed);
        assert!(review.end_run(new, RunEnd::Failed("scanCleanup.errors.io", None)));
        assert_eq!(review.page_run_state(1, false), PageRunState::Idle);
        assert!(!review.run_progress(new, &converted(1, 1, 1)));

        let next = review.begin_run(vec![2, 4], Options::default()).serial;
        assert!(review.run_progress(next, &converted(1, 2, 2)));
        assert!(review.end_run(next, RunEnd::Opened(Summary::default())));
        assert_eq!(review.page_run_state(2, false), PageRunState::Processed);
        assert_eq!(review.page_run_state(4, false), PageRunState::Idle);
    }

    #[test]
    fn page_run_state_tracks_detection_cleanup_and_invalidates_on_edit() {
        let mut review = Review::default();
        let d = review.begin(basis(1), 4);
        let detect_serial = d.serial;
        assert_eq!(review.page_run_state(1, false), PageRunState::Detecting);
        assert_eq!(review.page_run_state(2, false), PageRunState::Idle);
        assert!(review.progress(detect_serial, 2, 4));
        assert_eq!(review.page_run_state(2, false), PageRunState::Idle);
        assert_eq!(review.page_run_state(3, false), PageRunState::Detecting);
        assert_eq!(review.page_run_state(3, true), PageRunState::Idle);

        // Cleanup of a subset of pages [2, 4].
        let run_serial = review.begin_run(vec![2, 4], Options::default()).serial;
        assert_eq!(review.page_run_state(2, false), PageRunState::Processing);
        assert_eq!(review.page_run_state(4, false), PageRunState::Idle);
        assert!(review.run_progress(run_serial, &converted(1, 2, 2)));
        assert_eq!(review.page_run_state(2, false), PageRunState::Processed);
        assert_eq!(review.page_run_state(4, false), PageRunState::Processing);
        assert!(review.run_progress(run_serial, &converted(2, 2, 4)));
        assert!(review.end_run(run_serial, RunEnd::Opened(Summary::default())));
        assert_eq!(review.page_run_state(2, false), PageRunState::Processed);
        assert_eq!(review.page_run_state(4, false), PageRunState::Processed);
        assert_eq!(review.page_run_state(1, false), PageRunState::Idle);

        // Editing options clears stale processed markers.
        assert!(review.edit(|o| o.crop = !o.crop));
        assert_eq!(review.page_run_state(2, false), PageRunState::Idle);
        assert_eq!(review.page_run_state(4, false), PageRunState::Idle);
    }

    #[test]
    fn margin_edit_keeps_detection_but_replaces_the_matched_size_review() {
        use crate::scan::{
            job::{Layout, MatchedSizeEntry, PageRecord, SizeReviewAxes, SizeReviewRole},
            settings::{Half, Margins},
        };

        let dir = tempfile::tempdir().unwrap();
        let mut review = Review::default();
        assert!(review.edit(|o| o.set_document_margins(Margins::all(9.0))));
        let old_options = review.options.clone();
        let serial = review.begin(basis(1), 1).serial;
        let stop = review.detecting.as_ref().unwrap().stop.clone();
        assert!(review.edit(|o| o.set_document_margins(Margins::all(4.0))));
        assert!(!review.wants_detection(1));
        assert!(!stop.stopped());
        assert_eq!(review.detecting.as_ref().unwrap().serial, serial);
        assert!(review.progress(serial, 1, 1));
        let record = PageRecord {
            page: 1,
            layout: Layout::Spread,
            confidence: 0.95,
            recommended: None,
            reason: None,
            rotation: 0,
            content: Default::default(),
            cut: Some(0.43),
            conflict: false,
            cohort_conflict: None,
            decision_basis: None,
            text_axis_sideways: false,
            suggested_keep_half: None,
            alternate_view: None,
        };
        let size_review = |target: f64| MatchedSizeReview {
            settled: true,
            total_count: 1,
            target_width_points: Some(target),
            target_height_points: Some(target),
            entries: vec![MatchedSizeEntry {
                page: 1,
                half: Half::Left,
                axes: SizeReviewAxes::Width,
                role: SizeReviewRole::FittedToCanvas,
                width_points: target + 20.0,
                height_points: target,
            }],
            ..Default::default()
        };
        let old_sig = matched_size_signature(&old_options);
        let records = Records::for_test(
            dir.path(),
            basis(1),
            old_options.detection_signature(),
            vec![record],
        )
        .with_matched_size_review(&old_options, size_review(120.0));
        assert!(review.settle(serial, Ok(records)));
        let measured = review.current(1).unwrap().clone();
        assert_eq!(measured.pages[0].cut, Some(0.43));
        assert!(!review.wants_detection(1));
        assert!(
            review.size_warnings(1).by_page.is_empty(),
            "old frame warning is stale"
        );
        let new_sig = matched_size_signature(&review.options);
        assert_ne!(old_sig, new_sig);

        // Undo finds the old settled review, not another detection.
        assert!(review.undo());
        assert!(Arc::ptr_eq(review.current(1).unwrap(), &measured));
        assert_eq!(matched_size_signature(&review.options), old_sig);
        assert!(review.size_warnings(1).entry_for(1).is_some());
        assert_eq!(
            review
                .size_warnings(1)
                .review
                .as_ref()
                .unwrap()
                .target_width_points,
            Some(120.0)
        );
        assert!(review.redo());
        assert!(Arc::ptr_eq(review.current(1).unwrap(), &measured));
        assert!(review.size_warnings(1).by_page.is_empty());

        // A fresh preview's new-size result is adopted under the new signature.
        assert!(review.record_matched_size_review(1, new_sig, size_review(90.0)));
        assert_eq!(
            review
                .size_warnings(1)
                .review
                .as_ref()
                .unwrap()
                .target_width_points,
            Some(90.0)
        );
        assert!(review.size_warnings(1).entry_for(1).is_some());
        let width = |review: &Review| review.displayed_size(1).unwrap().target_width_points;
        assert_eq!(width(&review), Some(90.0));
        assert!(review.undo());
        assert_eq!(width(&review), Some(120.0));
        assert!(review.edit(|o| o.set_document_margins(Margins::all(15.0))));
        assert_eq!(width(&review), Some(120.0));
        assert!(review.displayed_size(2).is_none());
        assert!(Arc::ptr_eq(review.current(1).unwrap(), &measured));
        assert!(!review.wants_detection(1));
        assert!(review.size_warnings(1).by_page.is_empty());
    }

    #[test]
    fn size_warnings_are_cached_unified_keyed_by_measurement_and_survive_manual_crop() {
        use crate::scan::{
            findings,
            job::{Layout, MatchedSizeEntry, PageRecord, SizeReviewAxes, SizeReviewRole},
            settings::Half,
        };

        let dir = tempfile::tempdir().unwrap();
        let make_record = |page: u32| PageRecord {
            page,
            layout: Layout::Single,
            confidence: 0.95,
            recommended: None,
            reason: None,
            rotation: 0,
            content: Default::default(),
            cut: None,
            conflict: false,
            cohort_conflict: None,
            decision_basis: None,
            text_axis_sideways: false,
            suggested_keep_half: None,
            alternate_view: None,
        };
        let make_entry = |page: u32, role: SizeReviewRole, w: f64, h: f64| MatchedSizeEntry {
            page,
            half: Half::Full,
            axes: SizeReviewAxes::Width,
            role,
            width_points: w,
            height_points: h,
        };

        let mut review = Review::default();
        review.edit(|o| o.layout_mode = LayoutMode::ForceSingle);

        // Initial settled detection flags pages 1 and 20 at target 111.8 x 133.9 pt.
        let initial_size_review = MatchedSizeReview {
            settled: true,
            total_count: 2,
            target_width_points: Some(111.7506),
            target_height_points: Some(133.92),
            entries: vec![
                make_entry(1, SizeReviewRole::SetsSize, 111.7506, 133.92),
                make_entry(20, SizeReviewRole::FittedToCanvas, 224.0221, 94.08),
            ],
            ..Default::default()
        };
        let det_serial = review.begin(basis(1), 20).serial;
        let records = Records::for_test(
            dir.path(),
            basis(1),
            review.options.detection_signature(),
            (1..=20).map(make_record).collect(),
        )
        .with_matched_size_review(&review.options, initial_size_review);
        assert!(review.settle(det_serial, Ok(records)));

        // R6.4: repeated reads return the exact same cached Arc without recomputing.
        let w1 = review.size_warnings(1);
        let w2 = review.size_warnings(1);
        assert!(Arc::ptr_eq(&w1, &w2));
        assert_eq!(
            findings::flagged_pages(20, review.current(1).map(Arc::as_ref), &review.options, &w1),
            vec![1, 20]
        );
        assert_eq!(w1.jump().map(|j| j.page), Some(1));

        // R6.2: "Keep this size" acknowledges page 20 for target 111.8 x 133.9 pt.
        assert!(review.acknowledge_size_page(1, 20));
        let w_acked = review.size_warnings(1);
        assert!(w_acked.entry_for(20).is_none());
        assert_eq!(
            findings::flagged_pages(
                20,
                review.current(1).map(Arc::as_ref),
                &review.options,
                &w_acked
            ),
            vec![1]
        );

        // Exclude page 1: old detection review no longer matches signature (empty warnings).
        assert!(review.edit(|o| o.edit_page(1, |p| p.excluded = true)));
        assert!(review.size_warnings(1).by_page.is_empty());

        // R6.1 + R6.2: fresh base preview settles with a NEW target (100 x 99 pt) -> page 20
        // asks again consistently across badge, count, jump banner, and Page tab.
        let excluded_sig = matched_size_signature(&review.options);
        let excluded_review = MatchedSizeReview {
            settled: true,
            total_count: 1,
            target_width_points: Some(100.0),
            target_height_points: Some(99.0),
            entries: vec![make_entry(
                20,
                SizeReviewRole::FittedToCanvas,
                224.0221,
                94.08,
            )],
            ..Default::default()
        };
        assert!(review.record_matched_size_review(1, excluded_sig, excluded_review));
        let w_new = review.size_warnings(1);
        assert!(w_new.entry_for(20).is_some());
        assert_eq!(w_new.jump().map(|j| j.page), Some(20));
        assert_eq!(
            findings::flagged_pages(
                20,
                review.current(1).map(Arc::as_ref),
                &review.options,
                &w_new
            ),
            vec![20]
        );

        // Control: undoing back to target 111.8 x 133.9 retains page 20's original acknowledgment.
        assert!(review.undo());
        let w_revisited = review.size_warnings(1);
        assert!(w_revisited.entry_for(20).is_none());
        assert_eq!(
            findings::flagged_pages(
                20,
                review.current(1).map(Arc::as_ref),
                &review.options,
                &w_revisited
            ),
            vec![1]
        );

        // Redo back to excluded page 1, then draw a manual crop on page 20 that is STILL too wide.
        assert!(review.redo());
        assert!(review.edit(|o| {
            o.edit_page(20, |p| {
                p.manual_content_boxes.full = Some(Rect {
                    rotation_degrees: 0,
                    x_normalized: 0.05,
                    y_normalized: 0.1,
                    width_normalized: 0.85,
                    height_normalized: 0.5,
                });
            });
        }));
        // Only the visible dimensions stay while the crop is measured.
        assert_eq!(
            review.displayed_size(1).unwrap().target_width_points,
            Some(100.0)
        );
        assert!(review.size_warnings(1).by_page.is_empty());

        // R6.3: fresh settled base preview for the cropped page is NOT hidden by the manual box.
        let cropped_sig = matched_size_signature(&review.options);
        let cropped_review = MatchedSizeReview {
            settled: true,
            total_count: 1,
            target_width_points: Some(100.0),
            target_height_points: Some(99.0),
            entries: vec![make_entry(20, SizeReviewRole::FittedToCanvas, 205.4, 108.0)],
            ..Default::default()
        };
        assert!(review.record_matched_size_review(1, cropped_sig, cropped_review));
        let w_cropped = review.size_warnings(1);
        assert!(w_cropped.entry_for(20).is_some());
        assert_eq!(w_cropped.jump().map(|j| j.page), Some(20));
        assert_eq!(
            findings::flagged_pages(
                20,
                review.current(1).map(Arc::as_ref),
                &review.options,
                &w_cropped
            ),
            vec![20]
        );
    }

    #[test]
    fn page_move_clears_finished_badges_and_delete_undo_restores_page_choices() {
        let mut review = Review::default();
        // Finish a cleanup run of page 1 -> processed_pages = {1}.
        let serial = review.begin_run(vec![1], Options::default()).serial;
        assert!(review.run_progress(serial, &converted(1, 1, 1)));
        assert!(review.end_run(serial, RunEnd::Opened(Summary::default())));
        assert_eq!(review.page_run_state(1, false), PageRunState::Processed);

        // Moving page 1 to the end clears historical finished badges (R3.4).
        let move_map = PageMap::move_pages(3, &[0], 3).unwrap();
        review.moved(&move_map, Some(10));
        assert!(review.processed_pages.is_empty());
        assert_eq!(review.page_run_state(1, false), PageRunState::Idle);
        assert_eq!(review.page_run_state(3, false), PageRunState::Idle);

        // Set per-page choices on page 2 (excluded + 90 deg rotation + manual crop), then delete page 2.
        let crop = Rect {
            rotation_degrees: 90,
            x_normalized: 0.1,
            y_normalized: 0.15,
            width_normalized: 0.6,
            height_normalized: 0.7,
        };
        assert!(review.edit(|o| {
            o.edit_page(2, |p| {
                p.excluded = true;
                p.rotate_to(90);
                p.manual_content_boxes.full = Some(crop);
            });
        }));
        let delete_map = PageMap::delete(3, &[1]).unwrap();
        review.moved(&delete_map, Some(11));
        assert!(!review.options.page(1).excluded);
        assert!(!review.options.page(2).excluded);

        // Undoing the deletion brings back page 2's own exclusion, rotation, and manual crop (R3.2).
        review.moved(&delete_map.invert(), Some(11));
        let restored = review.options.page(2);
        assert!(restored.excluded);
        assert_eq!(restored.rotation_degrees, 90);
        assert_eq!(restored.manual_content_boxes.full, Some(crop));

        // Redoing the deletion drops it again, and a second undo restores it again.
        review.moved(&delete_map, Some(11));
        assert!(!review.options.page(2).excluded);
        review.moved(&delete_map.invert(), Some(11));
        assert!(review.options.page(2).excluded);
        assert_eq!(review.options.page(2).rotation_degrees, 90);

        // A genuinely new inserted page under a different checkpoint still inherits defaults.
        review.moved(&delete_map, Some(11));
        let insert_map = PageMap::insert(2, 1, 1).unwrap();
        review.moved(&insert_map, Some(12));
        assert!(!review.options.page(2).excluded);
        assert_eq!(review.options.page(2).rotation_degrees, 0);
        assert_eq!(review.options.page(2).manual_content_boxes.full, None);
    }

    /// Turning or cropping a page in the document takes away what was placed on it by coordinates.
    #[test]
    fn a_redrawn_page_loses_its_boxes_until_undo_and_keeps_the_rest() {
        use crate::scan::settings::CopyScope;

        let mut review = Review::default();
        let crop = Rect {
            rotation_degrees: 0,
            x_normalized: 0.1,
            y_normalized: 0.1,
            width_normalized: 0.5,
            height_normalized: 0.8,
        };
        assert!(review.edit(|o| {
            o.edit_page(1, |p| p.manual_content_boxes.full = Some(crop));
            o.copy_page_to_scope(1, 3, &[1], CopyScope::All);
        }));
        assert!(review.edit(|o| o.edit_page(2, |p| p.excluded = true)));
        let turned = PageMap::touch(3, &[1]).unwrap();
        for _ in 0..2 {
            review.moved(&turned, Some(7));
            let page = review.options.page(2);
            assert_eq!(page.manual_content_boxes.full, None);
            assert!(page.excluded);
            for other in [1, 3] {
                let page = review.options.page(other);
                assert_eq!(page.manual_content_boxes.full, Some(crop));
            }
            review.moved(&turned.invert(), Some(7));
            let page = review.options.page(2);
            assert_eq!(page.manual_content_boxes.full, Some(crop));
            assert!(page.excluded);
        }
        // Undo of a choice does not bring the box back either.
        review.moved(&turned, Some(7));
        assert!(review.undo());
        assert!(!review.options.page(2).excluded);
        assert_eq!(review.options.page(2).manual_content_boxes.full, None);
        assert!(review.redo());
        assert!(review.options.page(2).excluded);
        assert_eq!(review.options.page(2).manual_content_boxes.full, None);
    }

    /// A crop that every page had, and that is taken back, does not return through Undo or Redo to a
    /// page that was turned, cropped or added since.
    #[test]
    fn undo_and_redo_never_bring_a_box_to_a_page_drawn_anew_or_added() {
        use crate::scan::settings::{CopyScope, OutputMode, Split};

        let crop = Rect {
            rotation_degrees: 0,
            x_normalized: 0.1,
            y_normalized: 0.1,
            width_normalized: 0.5,
            height_normalized: 0.8,
        };
        let turned = PageMap::touch(3, &[1]).unwrap();
        let inserted = PageMap::insert(3, 1, 1).unwrap();
        for map in [&turned, &inserted] {
            for undone in [false, true] {
                let mut review = Review::default();
                assert!(review.edit(|o| {
                    o.edit_page(1, |p| {
                        p.manual_content_boxes.full = Some(crop);
                        p.manual_split = Some(Split {
                            x_normalized: 0.5,
                            rotation_degrees: 0,
                        });
                        p.output_mode_override = Some(OutputMode::Color);
                    });
                    o.copy_page_to_scope(1, 3, &[1], CopyScope::All);
                }));
                assert!(review.edit(|o| o.edit_all_pages(|p| *p = PageOverride::default())));
                if undone {
                    assert!(review.undo() && review.undo());
                }
                review.moved(map, Some(7));
                for _ in 0..2 {
                    if undone {
                        assert!(review.redo());
                    } else {
                        assert!(review.undo());
                    }
                    let page = review.options.page(2);
                    assert!(page.manual_content_boxes.is_empty());
                    assert_eq!(page.manual_split, None);
                    let mode = Some(OutputMode::Color);
                    assert_eq!(page.output_mode_override, mode, "it needs no coordinates");
                    for same in [1, 3] {
                        let page = review.options.page(same);
                        assert_eq!(page.manual_content_boxes.full, Some(crop));
                        assert!(page.manual_split.is_some());
                    }
                    if undone {
                        assert!(review.undo());
                    } else {
                        assert!(review.redo());
                    }
                    assert_eq!(review.options.page(2), PageOverride::default());
                }
            }
        }
    }

    /// The turn taken back gives the page its box again, but not to choices from before the box.
    #[test]
    fn a_turn_taken_back_leaves_the_history_of_a_box_in_order() {
        use crate::scan::settings::CopyScope;

        let mut review = Review::default();
        let crop = Rect {
            rotation_degrees: 0,
            x_normalized: 0.1,
            y_normalized: 0.1,
            width_normalized: 0.5,
            height_normalized: 0.8,
        };
        assert!(review.edit(|o| {
            o.edit_page(1, |p| p.manual_content_boxes.full = Some(crop));
            o.copy_page_to_scope(1, 3, &[1], CopyScope::All);
        }));
        let turned = PageMap::touch(3, &[1]).unwrap();
        review.moved(&turned, Some(7));
        review.moved(&turned.invert(), Some(7));
        let page = |review: &Review| review.options.page(2).manual_content_boxes.full;
        assert_eq!(page(&review), Some(crop));
        assert!(review.undo());
        assert_eq!(page(&review), None);
        assert!(review.redo());
        assert_eq!(page(&review), Some(crop));
    }

    #[test]
    fn delete_undo_restores_effective_inherited_choices_after_apply_to_all() {
        use crate::scan::settings::CopyScope;

        let mut review = Review::default();
        let crop_90 = Rect {
            rotation_degrees: 90,
            x_normalized: 0.1,
            y_normalized: 0.1,
            width_normalized: 0.8,
            height_normalized: 0.8,
        };
        assert!(review.edit(|o| {
            o.edit_page(1, |p| {
                p.rotate_to(90);
                p.manual_content_boxes.full = Some(crop_90);
            });
            o.copy_page_to_scope(1, 3, &[1], CopyScope::All);
        }));
        assert!(review.options.page_overrides.is_empty());
        assert_eq!(review.options.page(2).rotation_degrees, 90);

        // Delete page 2, then apply 180 deg to all surviving pages.
        let delete_p2 = PageMap::delete(3, &[1]).unwrap();
        review.moved(&delete_p2, Some(42));
        assert!(review.edit(|o| {
            o.edit_page(1, |p| {
                p.rotate_to(180);
                p.manual_content_boxes.full = None;
            });
            o.copy_page_to_scope(1, 2, &[1], CopyScope::All);
        }));
        assert_eq!(review.options.page(1).rotation_degrees, 180);
        assert_eq!(review.options.page(2).rotation_degrees, 180);

        // Undoing the deletion must restore page 2's effective 90 deg rotation and crop.
        review.moved(&delete_p2.invert(), Some(42));
        assert_eq!(review.options.page(1).rotation_degrees, 180);
        assert_eq!(review.options.page(2).rotation_degrees, 90);
        assert_eq!(
            review.options.page(2).manual_content_boxes.full,
            Some(crop_90)
        );
        assert_eq!(review.options.page(3).rotation_degrees, 180);
    }

    #[test]
    fn undo_and_redo_survive_page_reorder_and_drop_deleted_page_entries() {
        use crate::scan::settings::Margins;

        let mut review = Review::default();
        let crop = Rect {
            rotation_degrees: 0,
            x_normalized: 0.05,
            y_normalized: 0.1,
            width_normalized: 0.85,
            height_normalized: 0.75,
        };
        assert!(review.edit(|o| {
            o.edit_page(2, |p| p.manual_content_boxes.full = Some(crop));
        }));
        assert!(review.edit(|o| {
            o.edit_page(3, |p| p.rotate_to(90));
        }));
        assert!(review.edit(|o| o.margins_mm = Margins::all(12.0)));

        // Reorder: move page 3 (0-based 2) to position 0 -> [old3, old1, old2].
        let reorder = PageMap::move_pages(3, &[2], 0).unwrap();
        review.moved(&reorder, Some(50));
        assert!(review.can_undo());
        assert_eq!(review.options.page(1).rotation_degrees, 90);
        assert_eq!(review.options.page(3).manual_content_boxes.full, Some(crop));

        // Undo document edit, then rotation (now on page 1), then crop (now on page 3).
        assert!(review.undo());
        assert_eq!(review.options.margins_mm, Margins::default());
        assert!(review.undo());
        assert_eq!(review.options.page(1).rotation_degrees, 0);
        assert_eq!(review.options.page(3).manual_content_boxes.full, Some(crop));
        assert!(review.undo());
        assert_eq!(review.options.page(3).manual_content_boxes.full, None);

        // Redo restores them at their remapped positions.
        assert!(review.redo() && review.redo() && review.redo());
        assert_eq!(review.options.page(3).manual_content_boxes.full, Some(crop));
        assert_eq!(review.options.page(1).rotation_degrees, 90);
        assert_eq!(review.options.margins_mm, Margins::all(12.0));

        // Deleting page 1 drops the rotation delta while keeping surviving page 3's crop delta
        // (now at page 2) and the document margin delta.
        let delete_p1 = PageMap::delete(3, &[0]).unwrap();
        review.moved(&delete_p1, Some(51));
        assert!(review.undo()); // margin
        assert_eq!(review.options.margins_mm, Margins::default());
        assert!(review.undo()); // crop on surviving page 2 (deleted page 1's rotation delta was dropped)
        assert_eq!(review.options.page(2).manual_content_boxes.full, None);
        assert!(!review.can_undo());
    }

    fn boxed(x_normalized: f64) -> Rect {
        Rect {
            rotation_degrees: 0,
            x_normalized,
            y_normalized: 0.1,
            width_normalized: 0.5,
            height_normalized: 0.8,
        }
    }

    fn crop_all(review: &mut Review, crop: Rect) {
        assert!(
            review.edit(|o| o.edit_all_pages(|page| page.manual_content_boxes.full = Some(crop)))
        );
    }

    /// A deleted page inherited the first crop. Undo gives it back so, not with the crop as its own.
    #[test]
    fn a_page_deleted_between_two_crops_of_all_pages_undoes_with_the_others() {
        let (a, b) = (boxed(0.1), boxed(0.2));
        let crops = |review: &Review| {
            [1, 2, 3].map(|page| review.options.page(page).manual_content_boxes.full)
        };
        let mut review = Review::default();
        crop_all(&mut review, a);
        let delete = PageMap::delete(3, &[1]).unwrap();
        review.moved(&delete, Some(7));
        crop_all(&mut review, b);
        review.moved(&delete.invert(), Some(7));
        for _ in 0..2 {
            assert_eq!(crops(&review), [Some(b), Some(a), Some(b)]);
            assert!(review.undo());
            assert_eq!(crops(&review), [Some(a); 3]);
            assert!(review.undo());
            assert_eq!(crops(&review), [None; 3]);
            assert_eq!(review.options, Options::default());
            assert!(!review.can_undo());
            assert!(review.redo() && review.redo());
        }
    }

    /// The choice of a page that is gone is no step of its own, and returns with the page.
    #[test]
    fn an_edit_of_a_deleted_page_can_be_undone_once_the_page_is_back() {
        let mut review = Review::default();
        assert!(review.edit(|o| o.edit_page(1, |page| page.excluded = true)));
        assert!(review.edit(|o| o.edit_page(2, |page| page.excluded = true)));
        let delete = PageMap::delete(3, &[1]).unwrap();
        review.moved(&delete, Some(7));
        assert!(review.undo());
        assert!(!review.can_undo());
        assert!(review.redo());
        assert!(!review.can_redo());
        review.moved(&delete.invert(), Some(7));
        let excluded = |review: &Review| [1, 2, 3].map(|page| review.options.page(page).excluded);
        assert_eq!(excluded(&review), [true, true, false]);
        assert!(review.undo());
        assert_eq!(excluded(&review), [true, false, false]);
        assert!(review.undo());
        assert_eq!(review.options, Options::default());
    }

    /// Any mix of scan edits and page operations, taken back in any order, ends at the start, and made
    /// again in any order it ends where it was.
    #[test]
    fn random_scan_and_page_steps_undo_to_the_start_and_redo_to_the_end() {
        struct Random(u64);
        impl Random {
            fn below(&mut self, limit: u32) -> u32 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                (self.0 >> 33) as u32 % limit
            }
        }
        /// The document's own history of page operations, beside the review's.
        struct Pages {
            count: u32,
            done: Vec<(PageMap, u64)>,
            undone: Vec<(PageMap, u64)>,
        }
        impl Pages {
            fn undo(&mut self, review: &mut Review) -> bool {
                let Some((map, key)) = self.done.pop() else {
                    return false;
                };
                review.moved(&map.invert(), Some(key));
                self.count = map.previous_count();
                self.undone.push((map, key));
                true
            }

            fn redo(&mut self, review: &mut Review) -> bool {
                let Some((map, key)) = self.undone.pop() else {
                    return false;
                };
                review.moved(&map, Some(key));
                self.count = map.next_count();
                self.done.push((map, key));
                true
            }
        }
        fn edit(review: &mut Review, random: &mut Random, count: u32) {
            let page = 1 + random.below(count);
            let crop = boxed(0.05 * f64::from(1 + random.below(6)));
            let kind = random.below(7);
            review.edit(|o| match kind {
                0 => o.edit_page(page, |own| own.excluded = !own.excluded),
                1 => o.edit_page(page, |own| own.manual_content_boxes.full = Some(crop)),
                2 => o.edit_page(page, |own| own.rotate_to((own.rotation_degrees + 90) % 360)),
                3 => o.edit_all_pages(|all| all.manual_content_boxes.full = Some(crop)),
                4 => o.edit_all_pages(|all| all.rotate_to((all.rotation_degrees + 90) % 360)),
                5 => o.reset_pages([page]),
                _ => o.crop = !o.crop,
            });
        }
        fn operate(review: &mut Review, random: &mut Random, pages: &mut Pages, key: u64) {
            let count = pages.count;
            let page = random.below(count);
            let map = match random.below(4) {
                0 if count > 1 => PageMap::delete(count, &[page]),
                1 => PageMap::insert(count, page, 1 + random.below(2)),
                2 => PageMap::move_pages(count, &[page], random.below(count + 1)),
                _ => PageMap::touch(count, &[page]),
            }
            .unwrap();
            pages.undone = vec![(map, key)];
            pages.redo(review);
        }
        /// Takes steps of both histories in a random order until neither has one left.
        fn all(
            review: &mut Review,
            pages: &mut Pages,
            random: &mut Random,
            scan: fn(&mut Review) -> bool,
            page: fn(&mut Pages, &mut Review) -> bool,
        ) {
            loop {
                let scan_first = random.below(2) == 0;
                let more = (scan_first && scan(review))
                    || page(pages, review)
                    || (!scan_first && scan(review));
                if !more {
                    break;
                }
            }
        }

        for seed in 1..=300u64 {
            let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let mut review = Review::default();
            // The stored choices have arrived, or still may.
            if seed <= 150 {
                review.load_state = LoadState::Loaded;
            }
            let mut pages = Pages {
                count: 4,
                done: Vec::new(),
                undone: Vec::new(),
            };
            for step in 0..24 {
                match random.below(10) {
                    0..=3 => edit(&mut review, &mut random, pages.count),
                    4..=6 => operate(&mut review, &mut random, &mut pages, step),
                    7 => {
                        review.undo();
                    }
                    8 => {
                        review.redo();
                    }
                    _ => {
                        pages.undo(&mut review);
                    }
                }
            }
            all(
                &mut review,
                &mut pages,
                &mut random,
                Review::redo,
                Pages::redo,
            );
            let end = review.options.clone();
            for _ in 0..2 {
                all(
                    &mut review,
                    &mut pages,
                    &mut random,
                    Review::undo,
                    Pages::undo,
                );
                assert_eq!(review.options, Options::default(), "seed {seed}, undone");
                assert_eq!(pages.count, 4);
                all(
                    &mut review,
                    &mut pages,
                    &mut random,
                    Review::redo,
                    Pages::redo,
                );
                assert_eq!(review.options, end, "seed {seed}, redone");
            }
        }
    }

    #[test]
    fn unchanged_matched_size_review_does_not_bump_revision() {
        let mut review = Review::default();
        let sig = matched_size_signature(&review.options);
        let measured = MatchedSizeReview {
            settled: true,
            target_width_points: Some(420.0),
            target_height_points: Some(595.0),
            ..Default::default()
        };

        assert!(!review.has_settled_matched_size(1));
        assert!(review.record_matched_size_review(1, sig.clone(), measured.clone()));
        assert!(review.has_settled_matched_size(1));
        let rev_after_first = review.state_revision();
        let ptr_after_first = review.size_warnings_ptr(1);

        // Recording the exact same settled measurement again (e.g., on every base preview while
        // paging through a book) must be a no-op with zero revision or Arc churn.
        assert!(!review.record_matched_size_review(1, sig.clone(), measured.clone()));
        assert_eq!(review.state_revision(), rev_after_first);
        assert_eq!(review.size_warnings_ptr(1), ptr_after_first);

        // A genuinely changed measurement bumps revision and refreshes the warnings pointer.
        let changed = MatchedSizeReview {
            target_width_points: Some(430.0),
            ..measured
        };
        assert!(review.record_matched_size_review(1, sig, changed));
        assert_ne!(review.state_revision(), rev_after_first);
        assert_ne!(review.size_warnings_ptr(1), ptr_after_first);

        // Unsettled reviews are ignored and never claim settlement.
        let unsettled = MatchedSizeReview {
            settled: false,
            target_width_points: Some(440.0),
            ..Default::default()
        };
        let rev_before_unsettled = review.state_revision();
        assert!(!review.record_matched_size_review(
            1,
            matched_size_signature(&review.options),
            unsettled
        ));
        assert_eq!(review.state_revision(), rev_before_unsettled);
    }
}
