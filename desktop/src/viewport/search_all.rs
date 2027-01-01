//! Search across all open documents at once.
//!
//! One GPUI entity (`AllSearch`, owned via a per-app global) coordinates searches
//! across every open tab and window, deduplicating split views that share one
//! `SharedDocument` and reusing each document's `search::Pool` index worker with
//! bounded concurrency. Clicking a result or stepping with Next/Previous Match
//! activates that document's window and tab, jumps to the hit's page, paints its
//! marks, and scrolls the match into view (including cold tabs that wake on demand).
use super::{
    Status, Viewer,
    find::{connect, resolve, search_failure},
    results::{self, OVERSCAN},
    tab::Panel,
};
use crate::{
    jobs::files,
    search::{self, Event, Hit, Offset, Query, Request, Search},
    selection::layer::Mark,
    shell::{
        catalog::Strings,
        settings::Settings,
        status::{Message as _, Voice},
        theme::Theme,
    },
    store::reach::{self, BRIEF, SILENCE},
    ui::{
        self, ControlStates as _, SegmentOption, SegmentedControl, tokens, tooltip::TooltipExt as _,
    },
    workspace::{document::SharedDocument, session},
};
use evb_ui::Look;
use futures::FutureExt as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EntityId, Focusable, FontWeight, Global, Hsla,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Role, Styled, WeakEntity, Window, div,
    prelude::*, px, rgba, svg,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::{path::PathBuf, time::Duration};

/// Row heights in unscaled pixels for the virtualized all-documents list.
const DOC_ROW: f32 = 38.;
const HIT_ROW: f32 = 100.;
const ERROR_ROW: f32 = 54.;

/// Maximum number of cold documents whose `search::Pool` index worker and scratch
/// directory stay retained after an all-documents search completes. Protected cold
/// documents are never retained here; their scratch is cleared immediately on completion.
const MAX_RETAINED_COLD_POOLS: usize = 4;

/// Which documents the Search sidebar searches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::viewport) enum SearchScope {
    #[default]
    Current,
    All,
}

/// Stable identity for an open searchable document across tabs and windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum DocKey {
    /// Deduplicates linked tabs/panes sharing one `SharedDocument`.
    Shared(EntityId),
    /// Fallback for standalone views without a `SharedDocument` (e.g. unit tests).
    Viewer(EntityId),
}

/// Deferred target jump waiting for a woken cold tab to finish reopening.
#[derive(Clone, Debug)]
pub(super) struct PendingAllJump {
    pub doc_key: DocKey,
    pub page: usize,
    generation: u64,
    index: usize,
    revision: String,
}

impl PendingAllJump {
    fn live_query(&self, cx: &App) -> Option<String> {
        let all = AllSearch::try_entity(cx)?;
        let state = all.read(cx);
        if state.generation != self.generation || state.current != Some((self.doc_key, self.index))
        {
            return None;
        }
        let entry = state.entries.iter().find(|e| e.key == self.doc_key)?;
        (entry.revision == self.revision
            && entry.results.get(self.index)?.page_number as usize == self.page)
            .then(|| state.raw_query.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DocState {
    Opening,
    Deferred,
    Queued,
    Searching,
    Done,
    Failed(String),
}

pub(super) struct DocEntry {
    pub key: DocKey,
    pub title: String,
    pub source: Option<search::Source>,
    pub revision: String,
    pub shared: Option<WeakEntity<SharedDocument>>,
    pub viewer: WeakEntity<Viewer>,
    pub results: Vec<Hit>,
    pub visuals: search::visual::Visuals,
    pub truncated: bool,
    pub coverage: Option<search::Coverage>,
    pub state: DocState,
    pub folded: bool,
    pub from_cold: bool,
    pub protected: bool,
    pub invalidated: bool,
    /// How long the drive has not answered. None until it once takes `BRIEF`.
    waited: Option<Duration>,
    worker: Option<(Search, gpui::Task<()>)>,
}

impl DocEntry {
    fn show_status(&self) -> bool {
        self.is_silent()
            || matches!(self.state, DocState::Opening | DocState::Failed(_))
                && self.results.is_empty()
    }

    /// Its search goes on, but keeps no other document waiting.
    fn is_slow(&self) -> bool {
        self.waited >= Some(BRIEF)
    }

    fn is_silent(&self) -> bool {
        self.waited >= Some(SILENCE) && matches!(self.state, DocState::Queued | DocState::Searching)
    }

    fn rows_height(&self) -> f32 {
        match self.results.len() {
            0 => 0.,
            _ if self.folded => DOC_ROW,
            hits => DOC_ROW + hits as f32 * HIT_ROW,
        }
    }

    fn is_alive(&self) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|shared| shared.upgrade().is_some())
            || self.viewer.upgrade().is_some()
    }

    pub(super) fn mark<'a>(
        &'a self,
        query: &'a Query,
        index: usize,
        current: bool,
    ) -> Option<Mark<'a>> {
        let hit = self.results.get(index)?;
        Some(Mark {
            page: hit.page_number as usize,
            hit,
            query,
            results: &self.results,
            visuals: &self.visuals,
            current,
        })
    }

    fn cancel_worker(&mut self) {
        if let Some((worker, _)) = &self.worker {
            worker.cancel();
        }
        self.worker = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AllRow {
    Doc {
        doc_idx: usize,
        count: usize,
        truncated: bool,
    },
    Hit {
        doc_idx: usize,
        hit_idx: usize,
    },
    DocError {
        doc_idx: usize,
    },
}

impl AllRow {
    fn height(self) -> f32 {
        match self {
            Self::Doc { .. } => DOC_ROW,
            Self::Hit { .. } => HIT_ROW,
            Self::DocError { .. } => ERROR_ROW,
        }
    }
}

/// Computes total virtualized list height in O(documents) with zero allocations.
pub(super) fn total_height(entries: &[DocEntry]) -> f32 {
    let mut total = entries.iter().map(DocEntry::rows_height).sum();
    for entry in entries {
        if entry.show_status() {
            total += ERROR_ROW;
        }
    }
    total
}

/// Computes only the visible rows intersecting `[scrolled - overscan, scrolled + height + overscan]`
/// in O(documents + visible_rows), avoiding O(total_hits) allocations on every frame.
pub(super) fn visible_rows(
    entries: &[DocEntry],
    scale: f32,
    scrolled: f32,
    height: f32,
    overscan: f32,
) -> (Vec<(AllRow, f32)>, f32) {
    let total = total_height(entries);
    if total <= 0. || scale <= 0. {
        return (Vec::new(), total);
    }
    let min_px = scrolled - overscan;
    let max_px = scrolled + height + overscan;
    let mut rows = Vec::new();
    let mut top = 0.;
    for (doc_idx, entry) in entries.iter().enumerate() {
        if entry.results.is_empty() {
            continue;
        }
        let doc_bottom = top + DOC_ROW;
        if doc_bottom * scale >= min_px && top * scale <= max_px {
            rows.push((
                AllRow::Doc {
                    doc_idx,
                    count: entry.results.len(),
                    truncated: entry.truncated,
                },
                top,
            ));
        }
        top = doc_bottom;
        if !entry.folded {
            let hits_len = entry.results.len();
            let hits_bottom = top + hits_len as f32 * HIT_ROW;
            if hits_bottom * scale >= min_px && top * scale <= max_px {
                let min_unscaled = min_px / scale;
                let mut first = if min_unscaled <= top {
                    0
                } else {
                    (((min_unscaled - top) / HIT_ROW).floor() as usize).min(hits_len)
                };
                while first > 0 && (top + first as f32 * HIT_ROW) * scale >= min_px {
                    first -= 1;
                }
                while first < hits_len && (top + (first + 1) as f32 * HIT_ROW) * scale < min_px {
                    first += 1;
                }
                for hit_idx in first..hits_len {
                    let row_top = top + hit_idx as f32 * HIT_ROW;
                    if row_top * scale > max_px {
                        break;
                    }
                    rows.push((AllRow::Hit { doc_idx, hit_idx }, row_top));
                }
            }
            top = hits_bottom;
        }
    }
    for (doc_idx, entry) in entries.iter().enumerate() {
        if entry.show_status() {
            let err_bottom = top + ERROR_ROW;
            if err_bottom * scale >= min_px && top * scale <= max_px {
                rows.push((AllRow::DocError { doc_idx }, top));
            }
            top = err_bottom;
        }
    }
    (rows, total)
}

/// Finds `(row_top, row_height, total_height)` for a document header (`target_hit = None`)
/// or a specific hit row in O(documents) with zero allocations.
fn row_vertical_span(
    entries: &[DocEntry],
    target_doc: DocKey,
    target_hit: Option<usize>,
) -> Option<(f32, f32, f32)> {
    let mut found = None;
    let mut top = 0.;
    for entry in entries {
        if entry.results.is_empty() {
            continue;
        }
        if entry.key == target_doc && target_hit.is_none() {
            found = Some((top, DOC_ROW));
        }
        top += DOC_ROW;
        if !entry.folded {
            if entry.key == target_doc
                && let Some(hit_idx) = target_hit
                && hit_idx < entry.results.len()
            {
                found = Some((top + hit_idx as f32 * HIT_ROW, HIT_ROW));
            }
            top += entry.results.len() as f32 * HIT_ROW;
        }
    }
    for entry in entries {
        if entry.show_status() {
            top += ERROR_ROW;
        }
    }
    found.map(|(row_top, row_height)| (row_top, row_height, top))
}

/// Steps to the next or previous hit across all entries in O(documents) with zero allocations.
fn step_hit(
    entries: &[DocEntry],
    current: Option<(DocKey, usize)>,
    forward: bool,
) -> Option<(DocKey, usize)> {
    let first_non_empty = entries.iter().find(|e| !e.results.is_empty())?;
    let last_non_empty = entries.iter().rev().find(|e| !e.results.is_empty())?;
    let Some((cur_key, cur_idx)) = current else {
        return Some(if forward {
            (first_non_empty.key, 0)
        } else {
            (last_non_empty.key, last_non_empty.results.len() - 1)
        });
    };
    let Some(doc_pos) = entries
        .iter()
        .position(|e| e.key == cur_key && !e.results.is_empty())
    else {
        return Some(if forward {
            (first_non_empty.key, 0)
        } else {
            (last_non_empty.key, last_non_empty.results.len() - 1)
        });
    };
    if cur_idx >= entries[doc_pos].results.len() {
        return Some(if forward {
            (first_non_empty.key, 0)
        } else {
            (last_non_empty.key, last_non_empty.results.len() - 1)
        });
    }
    if forward {
        if cur_idx + 1 < entries[doc_pos].results.len() {
            return Some((cur_key, cur_idx + 1));
        }
        let next = entries[doc_pos + 1..]
            .iter()
            .chain(entries[..=doc_pos].iter())
            .find(|e| !e.results.is_empty())?;
        Some((next.key, 0))
    } else {
        if cur_idx > 0 {
            return Some((cur_key, cur_idx - 1));
        }
        let prev = entries[..doc_pos]
            .iter()
            .rev()
            .chain(entries[doc_pos..].iter().rev())
            .find(|e| !e.results.is_empty())?;
        Some((prev.key, prev.results.len() - 1))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavPos {
    Doc(usize),
    Hit(usize, usize),
}

fn nav_current(
    entries: &[DocEntry],
    header: Option<DocKey>,
    current: Option<(DocKey, usize)>,
) -> Option<NavPos> {
    if let Some(hkey) = header
        && let Some(doc_idx) = entries
            .iter()
            .position(|e| e.key == hkey && !e.results.is_empty())
    {
        return Some(NavPos::Doc(doc_idx));
    }
    if header.is_none()
        && let Some((ckey, cidx)) = current
        && let Some(doc_idx) = entries
            .iter()
            .position(|e| e.key == ckey && !e.results.is_empty())
    {
        if entries[doc_idx].folded {
            return Some(NavPos::Doc(doc_idx));
        }
        if cidx < entries[doc_idx].results.len() {
            return Some(NavPos::Hit(doc_idx, cidx));
        }
    }
    entries
        .iter()
        .position(|e| !e.results.is_empty())
        .map(NavPos::Doc)
}

fn nav_next(entries: &[DocEntry], pos: NavPos) -> Option<NavPos> {
    match pos {
        NavPos::Doc(d) => {
            if !entries[d].folded && !entries[d].results.is_empty() {
                return Some(NavPos::Hit(d, 0));
            }
            ((d + 1)..entries.len())
                .find(|&i| !entries[i].results.is_empty())
                .map(NavPos::Doc)
        }
        NavPos::Hit(d, h) => {
            if h + 1 < entries[d].results.len() {
                return Some(NavPos::Hit(d, h + 1));
            }
            ((d + 1)..entries.len())
                .find(|&i| !entries[i].results.is_empty())
                .map(NavPos::Doc)
        }
    }
}

fn nav_prev(entries: &[DocEntry], pos: NavPos) -> Option<NavPos> {
    match pos {
        NavPos::Hit(d, h) => {
            if h > 0 {
                Some(NavPos::Hit(d, h - 1))
            } else {
                Some(NavPos::Doc(d))
            }
        }
        NavPos::Doc(d) => (0..d)
            .rev()
            .find(|&i| !entries[i].results.is_empty())
            .map(|i| {
                if !entries[i].folded {
                    NavPos::Hit(i, entries[i].results.len() - 1)
                } else {
                    NavPos::Doc(i)
                }
            }),
    }
}

fn nav_home(entries: &[DocEntry]) -> Option<NavPos> {
    entries
        .iter()
        .enumerate()
        .find_map(|(i, e)| (!e.results.is_empty() && !e.folded).then_some(NavPos::Hit(i, 0)))
        .or_else(|| {
            entries
                .iter()
                .position(|e| !e.results.is_empty())
                .map(NavPos::Doc)
        })
}

fn nav_end(entries: &[DocEntry]) -> Option<NavPos> {
    entries
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, e)| {
            (!e.results.is_empty() && !e.folded).then(|| NavPos::Hit(i, e.results.len() - 1))
        })
        .or_else(|| {
            entries
                .iter()
                .rposition(|e| !e.results.is_empty())
                .map(NavPos::Doc)
        })
}

fn same_source(a: &search::Source, b: &search::Source) -> bool {
    match (a, b) {
        (
            search::Source::Pdf {
                grant: pa,
                pages: na,
            },
            search::Source::Pdf {
                grant: pb,
                pages: nb,
            },
        ) => pa.same_document(pb) && na == nb,
        (
            search::Source::Djvu {
                revision: ra,
                components: ca,
                ..
            },
            search::Source::Djvu {
                revision: rb,
                components: cb,
                ..
            },
        ) => ra == rb && ca.len() == cb.len(),
        _ => false,
    }
}

/// Reference row builder used in tests to cross-check `visible_rows` and `total_height`.
#[cfg(test)]
pub(super) fn all_rows(entries: &[DocEntry]) -> (Vec<(AllRow, f32)>, f32) {
    let mut rows = Vec::new();
    let mut top = 0.;
    let mut push = |row: AllRow| {
        rows.push((row, top));
        top += row.height();
    };
    for (doc_idx, entry) in entries.iter().enumerate() {
        if entry.results.is_empty() {
            continue;
        }
        push(AllRow::Doc {
            doc_idx,
            count: entry.results.len(),
            truncated: entry.truncated,
        });
        if !entry.folded {
            for hit_idx in 0..entry.results.len() {
                push(AllRow::Hit { doc_idx, hit_idx });
            }
        }
    }
    for (doc_idx, entry) in entries.iter().enumerate() {
        if entry.show_status() {
            push(AllRow::DocError { doc_idx });
        }
    }
    (rows, top)
}

/// Global holder for the single session-wide all-documents search entity.
struct AllSearchHost(Entity<AllSearch>);
impl Global for AllSearchHost {}

#[derive(Default)]
pub(super) struct AllSearch {
    pub query: Query,
    raw_query: String,
    pub generation: u64,
    pub entries: Vec<DocEntry>,
    origin: Option<DocKey>,
    origin_viewer: Option<WeakEntity<Viewer>>,
    membership_changed: bool,
    pub current: Option<(DocKey, usize)>,
    pub header: Option<DocKey>,
    pub cancelled: bool,
    pub error: Option<String>,
    /// True between synchronous `start_search` and the deferred workspace scan
    /// that creates the initial entries, so UI and tests observe running state immediately.
    pending_scan: bool,
    /// FIFO of cold `SharedDocument`s whose `search::Pool` stays warm, capped at
    /// `MAX_RETAINED_COLD_POOLS` so searching 30 cold books never leaves 30 index threads
    /// and scratch directories alive.
    retained_cold_pools: Vec<WeakEntity<SharedDocument>>,
    pub cut: HashSet<String>,
}

struct DocCandidate {
    state: DocState,
    key: DocKey,
    title: String,
    source: Option<search::Source>,
    revision: String,
    shared: Option<WeakEntity<SharedDocument>>,
    viewer: WeakEntity<Viewer>,
    warm: bool,
    protected: bool,
    active_pane: bool,
    is_origin: bool,
}

fn max_concurrent_searches() -> usize {
    if crate::jobs::host_tier() == crate::jobs::HostTier::Low {
        1
    } else {
        2
    }
}

pub(super) fn localized_search_error(code: &str, cx: &App) -> String {
    let key = match code {
        "stale" | "stale-revision" | "revision" => "errors.search.reopen",
        _ => "errors.search.unavailable",
    };
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

/// Extracts searchable source metadata from a warm or cold `Viewer` tab.
fn candidate_from_viewer(
    viewer_entity: &Entity<Viewer>,
    is_origin: bool,
    active_pane: bool,
    cx: &App,
) -> Option<DocCandidate> {
    let viewer = viewer_entity.read(cx);
    let key = viewer.doc_key(cx)?;
    let shared = viewer.owner();
    let locked = viewer.has_password_dialog();
    let mut title = viewer.title(cx);
    let (source, revision, state) = if !locked && let Some(doc) = &viewer.document {
        if title.is_empty() {
            title = doc
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        (
            Some(doc.search_source()),
            doc.revision.to_string(),
            DocState::Queued,
        )
    } else if let Some(cold) = viewer.cold_search_info() {
        if title.is_empty() {
            title = cold.title;
        }
        (Some(cold.source), cold.revision, DocState::Queued)
    } else {
        let state = if !locked && matches!(viewer.status, Status::Opening) {
            DocState::Opening
        } else {
            DocState::Failed(localized_search_error("unavailable", cx))
        };
        if title.is_empty() {
            title = viewer
                .options
                .file
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        (None, String::new(), state)
    };
    Some(DocCandidate {
        key,
        title,
        source,
        revision,
        state,
        shared: shared.map(Entity::downgrade),
        viewer: viewer_entity.downgrade(),
        warm: !locked && viewer.document.is_some(),
        protected: shared.is_some_and(|s| s.read(cx).protected),
        active_pane,
        is_origin,
    })
}

/// Collects every open searchable document across all workspace windows,
/// deduplicated by `DocKey` (preferring warm/origin views over cold/inactive linked panes),
/// with the origin document placed first.
fn collect_open_documents(origin: &WeakEntity<Viewer>, cx: &App) -> Vec<DocCandidate> {
    let origin_id = origin.upgrade().map(|v| v.entity_id());
    let mut windows = session::workspaces(cx);
    // Put the window holding the origin viewer first so tab order matches the active window.
    if let Some(origin_id) = origin_id
        && let Some(pos) = windows.iter().position(|handle| {
            handle.read(cx).is_ok_and(|workspace| {
                workspace
                    .agent_tabs()
                    .1
                    .into_iter()
                    .any(|(_, _, _, viewer)| viewer.entity_id() == origin_id)
            })
        })
        && pos > 0
    {
        let front = windows.remove(pos);
        windows.insert(0, front);
    }

    let mut order: Vec<DocKey> = Vec::new();
    let mut by_key: HashMap<DocKey, DocCandidate> = HashMap::new();
    let mut consider = |candidate: DocCandidate| {
        let key = candidate.key;
        if let Some(existing) = by_key.get_mut(&key) {
            let prefer = if candidate.source.is_some() != existing.source.is_some() {
                candidate.source.is_some()
            } else {
                candidate.is_origin
                    || (!existing.is_origin
                        && ((candidate.warm && !existing.warm)
                            || (candidate.warm == existing.warm
                                && candidate.active_pane
                                && !existing.active_pane)))
            };
            if prefer {
                *existing = candidate;
            }
        } else {
            order.push(key);
            by_key.insert(key, candidate);
        }
    };

    for handle in windows {
        let Ok(workspace) = handle.read(cx) else {
            continue;
        };
        let (_, tabs) = workspace.agent_tabs();
        let views: Vec<(bool, Entity<Viewer>)> = tabs
            .into_iter()
            .map(|(_, _, is_pane_active, viewer)| (is_pane_active, viewer.clone()))
            .collect();
        for (is_pane_active, viewer) in views {
            let is_origin = origin_id == Some(viewer.entity_id());
            if let Some(candidate) = candidate_from_viewer(&viewer, is_origin, is_pane_active, cx) {
                consider(candidate);
            }
        }
    }

    // Standalone viewer tests run without `Session` windows: still search the origin viewer.
    if let Some(origin_viewer) = origin.upgrade()
        && let Some(candidate) = candidate_from_viewer(&origin_viewer, true, true, cx)
    {
        consider(candidate);
    }

    let mut out: Vec<DocCandidate> = order
        .into_iter()
        .filter_map(|key| by_key.remove(&key))
        .collect();
    if let Some(pos) = out.iter().position(|c| c.is_origin)
        && pos > 0
    {
        let first = out.remove(pos);
        out.insert(0, first);
    }
    out
}

impl AllSearch {
    pub(super) fn entity(cx: &mut App) -> Entity<Self> {
        if let Some(host) = cx.try_global::<AllSearchHost>() {
            return host.0.clone();
        }
        let entity = cx.new(|_| Self::default());
        cx.set_global(AllSearchHost(entity.clone()));
        entity
    }

    pub(super) fn try_entity(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<AllSearchHost>().map(|host| host.0.clone())
    }

    pub(super) fn is_searching(&self) -> bool {
        self.pending_scan
            || self.entries.iter().any(|entry| {
                matches!(
                    entry.state,
                    DocState::Opening | DocState::Queued | DocState::Searching
                )
            })
    }

    pub(super) fn total_hits(&self) -> usize {
        self.entries.iter().map(|entry| entry.results.len()).sum()
    }

    pub(super) fn matching_docs(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| !entry.results.is_empty())
            .count()
    }

    pub(super) fn finished_docs(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| matches!(entry.state, DocState::Done | DocState::Failed(_)))
            .count()
    }

    pub(super) fn any_truncated(&self) -> bool {
        self.entries.iter().any(|entry| entry.truncated)
    }

    pub(super) fn any_incomplete_text(&self) -> bool {
        self.entries.iter().any(|entry| {
            entry
                .coverage
                .as_ref()
                .is_some_and(|cov| cov.incomplete_text || cov.truncated)
        })
    }

    pub(super) fn any_errors(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| matches!(entry.state, DocState::Failed(_)))
    }

    pub(super) fn can_step(&self) -> bool {
        self.total_hits() > 0
    }

    fn clear_cold_pool(shared: &Option<WeakEntity<SharedDocument>>, cx: &mut App) {
        if let Some(shared) = shared.as_ref().and_then(WeakEntity::upgrade) {
            shared.update(cx, |doc, _| doc.search.clear());
        }
    }

    fn drop_retained_cold_pool(&mut self, shared_id: EntityId) {
        self.retained_cold_pools
            .retain(|weak| weak.is_upgradable() && weak.entity_id() != shared_id);
    }

    fn retain_cold_pool(&mut self, shared: &Entity<SharedDocument>, cx: &mut App) {
        let id = shared.entity_id();
        self.drop_retained_cold_pool(id);
        self.retained_cold_pools.push(shared.downgrade());
        while self.retained_cold_pools.len() > MAX_RETAINED_COLD_POOLS {
            let oldest = self.retained_cold_pools.remove(0);
            if let Some(old_shared) = oldest.upgrade() {
                let old_key = DocKey::Shared(old_shared.entity_id());
                let keep = self.entries.iter().any(|entry| {
                    entry.key == old_key
                        && (!entry.from_cold || matches!(entry.state, DocState::Searching))
                });
                if !keep {
                    old_shared.update(cx, |doc, _| doc.search.clear());
                }
            }
        }
    }

    fn cancel_all_workers(&mut self, cx: &mut Context<Self>) {
        for entry in &mut self.entries {
            entry.cancel_worker();
            if entry.from_cold {
                entry.visuals = Default::default();
                if entry.protected || entry.state == DocState::Searching {
                    Self::clear_cold_pool(&entry.shared, cx);
                }
            }
            if matches!(
                entry.state,
                DocState::Opening | DocState::Queued | DocState::Searching
            ) {
                entry.state = DocState::Done;
            }
        }
        self.pending_scan = false;
    }

    /// Starts a new search across all open documents. Query validation happens
    /// synchronously; workspace discovery runs deferred so it never re-enters a
    /// borrowed `WorkspaceWindow`.
    pub(super) fn start_search(
        &mut self,
        query: Query,
        raw_query: String,
        origin_key: Option<DocKey>,
        origin_viewer: WeakEntity<Viewer>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_all_workers(cx);
        self.generation += 1;
        let generation = self.generation;
        let error = if query.text.is_empty() {
            None
        } else {
            query.admissible().err().map(|key| {
                cx.global::<Settings>()
                    .active
                    .strings
                    .count(key, query.limit())
            })
        };
        self.raw_query = raw_query;
        self.query = query.clone();
        self.entries.clear();
        self.origin = origin_key;
        self.origin_viewer = Some(origin_viewer.clone());
        self.membership_changed = false;
        self.current = None;
        self.header = None;
        self.cancelled = false;
        self.error = error.clone();
        self.cut.clear();
        let run = !query.text.is_empty() && error.is_none();
        self.pending_scan = run;
        cx.notify();

        if !run {
            return;
        }
        let entity = cx.entity();
        cx.defer(move |cx| {
            let candidates = collect_open_documents(&origin_viewer, cx);
            entity.update(cx, |all, cx| {
                if all.generation != generation || all.cancelled {
                    return;
                }
                all.pending_scan = false;
                all.entries = candidates
                    .into_iter()
                    .map(|c| DocEntry {
                        key: c.key,
                        title: c.title,
                        from_cold: !c.warm && c.source.is_some(),
                        source: c.source,
                        revision: c.revision,
                        shared: c.shared,
                        viewer: c.viewer,
                        results: Vec::new(),
                        visuals: Default::default(),
                        truncated: false,
                        coverage: None,
                        state: c.state,
                        folded: false,
                        protected: c.protected,
                        invalidated: false,
                        waited: None,
                        worker: None,
                    })
                    .collect();
                all.pump_queue(cx);
                cx.notify();
            });
        });
    }

    pub(super) fn cancel_run(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_searching() {
            return false;
        }
        self.cancelled = true;
        self.cancel_all_workers(cx);
        cx.notify();
        true
    }

    fn connect(
        entry: &DocEntry,
        source: search::Source,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> Result<(Search, gpui::Task<()>), crate::engine::Error> {
        let key = entry.key;
        connect(
            entry.shared.as_ref().and_then(WeakEntity::upgrade),
            source,
            &entry.revision,
            cx,
            move |all, event, cx| all.on_event(generation, key, event, cx),
        )
    }

    fn pump_queue(&mut self, cx: &mut Context<Self>) {
        if self.cancelled {
            return;
        }
        self.prune_closed();
        let (mut running, mut slow) = (0, Vec::new());
        for entry in &self.entries {
            match &entry.source {
                _ if entry.state != DocState::Searching => {}
                Some(source) if entry.is_slow() => {
                    slow.push((source.path().to_owned(), entry.waited));
                }
                _ => running += 1,
            }
        }
        let generation = self.generation;
        let query = self.query.clone();

        for idx in 0..self.entries.len() {
            if !matches!(self.entries[idx].state, DocState::Queued) {
                continue;
            }
            let Some(source) = self.entries[idx].source.clone() else {
                continue;
            };
            let path = source.path().to_owned();
            // One document asks for all of its drive.
            if let Some((_, waited)) = slow.iter().find(|slow| reach::same_drive(&slow.0, &path)) {
                self.entries[idx].waited = *waited;
                continue;
            }
            self.entries[idx].waited = self.entries[idx].waited.map(|_| Duration::ZERO);
            if running >= max_concurrent_searches() {
                continue;
            }
            match Self::connect(&self.entries[idx], source, generation, cx) {
                Ok((worker, task)) => {
                    worker.query(Request {
                        generation,
                        query: query.clone(),
                        offset: Offset::At(0),
                    });
                    self.entries[idx].state = DocState::Searching;
                    let asks = Self::ask_drive(self.entries[idx].key, path, cx);
                    let task = cx.spawn(async move |_, _| _ = futures::join!(task, asks));
                    self.entries[idx].worker = Some((worker, task));
                    running += 1;
                }
                Err(error) => {
                    self.entries[idx].state = DocState::Failed(search_failure(&error, cx));
                }
            }
        }
    }

    /// Asks the drive of a running search again and again, and says when it is late and when it then answers.
    fn ask_drive(key: DocKey, path: PathBuf, cx: &mut Context<Self>) -> gpui::Task<()> {
        cx.spawn(async move |this, cx| {
            let searching = |all: &Self| {
                let mut entries = all.entries.iter();
                entries.any(|entry| entry.key == key && entry.state == DocState::Searching)
            };
            let mut turn = 0;
            while this.read_with(cx, |all, _| searching(all)).unwrap_or(false) {
                let asked = path.clone();
                let ask = move || reach::ask(&asked, turn);
                let mut answer = files::run(path.clone(), cx.background_executor(), ask).fuse();
                let mut waited = Duration::ZERO;
                for next in [BRIEF, SILENCE] {
                    let late = cx.background_executor().timer(next - waited);
                    futures::select_biased! {
                        () = answer => break,
                        () = late.fuse() => waited = next,
                    }
                    let _ = this.update(cx, |all, cx| all.drive_waited(key, waited, cx));
                }
                if waited == SILENCE {
                    answer.await;
                }
                if !waited.is_zero() {
                    let _ = this.update(cx, |all, cx| all.drive_waited(key, Duration::ZERO, cx));
                }
                turn += 1;
                cx.background_executor().timer(BRIEF).await;
            }
        })
    }

    fn drive_waited(&mut self, key: DocKey, waited: Duration, cx: &mut Context<Self>) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) {
            entry.waited = Some(waited);
            // What comes so late does not turn the page.
            if entry.is_silent() && self.origin == Some(key) {
                self.origin_viewer = None;
            }
        }
        self.pump_queue(cx);
        cx.notify();
    }

    /// Keeps the rows a reader looks at in place when those of the document `idx` were `before` high.
    /// The first results of a search start at the top.
    fn hold_rows(&self, idx: usize, before: f32, cx: &mut Context<Self>) {
        let (above, rest) = self.entries.split_at(idx);
        let grown = rest[0].rows_height() - before;
        let high = |entries: &[DocEntry]| entries.iter().map(DocEntry::rows_height).sum::<f32>();
        let (end, below) = (high(above) + before, high(&rest[1..]));
        let is_late = rest[0].waited.is_some() && below > 0.;
        cx.defer(move |cx| {
            let views = session::workspaces(cx).into_iter();
            let views = views.filter_map(|handle| Some(handle.read(cx).ok()?.agent_tabs().1));
            let views = views.flatten().map(|(_, _, _, viewer)| viewer.read(cx));
            let lists = views.filter(|viewer| viewer.in_all_search());
            for sidebar in lists.filter_map(|viewer| viewer.tab.sidebar.as_ref()) {
                let (scale, scroll) = (sidebar.focuses.rows_scale.get(), &sidebar.focuses.scroll);
                let mut offset = scroll.offset();
                if end + below == 0. {
                    offset.y = px(0.);
                } else if end * scale <= -f32::from(offset.y) && (offset.y < px(0.) || is_late) {
                    offset.y -= px(grown * scale);
                }
                scroll.set_offset(offset);
            }
        });
    }

    pub(super) fn on_event(
        &mut self,
        generation: u64,
        doc_key: DocKey,
        event: Event,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation || self.cancelled {
            return;
        }
        let Some(idx) = self.entries.iter().position(|entry| entry.key == doc_key) else {
            return;
        };
        if !self.entries[idx].is_alive() {
            self.entries[idx].cancel_worker();
            self.entries.remove(idx);
            self.membership_changed = true;
            if self.current.is_some_and(|(key, _)| key == doc_key) {
                self.current = None;
            }
            if self.header == Some(doc_key) {
                self.header = None;
            }
            self.cut.clear();
            self.pump_queue(cx);
            cx.notify();
            return;
        }
        let keep_connected_visuals = match &event {
            Event::Results { provisional, .. } => *provisional || !self.entries[idx].from_cold,
            _ => false,
        };
        let visuals = if keep_connected_visuals {
            self.entries[idx]
                .worker
                .as_ref()
                .map(|(worker, _)| search::visual::Visuals::connected(worker))
        } else {
            None
        };
        let mut advance_queue = false;
        let mut auto_jump_origin: Option<(WeakEntity<Viewer>, usize)> = None;
        let mut cold_pool_action: Option<(bool, Option<WeakEntity<SharedDocument>>)> = None;

        match event {
            Event::Placed {
                window,
                page,
                ranges,
            } => {
                self.entries[idx].visuals.receive(window, page, ranges);
            }
            Event::Progress { .. } => {}
            Event::Failed {
                generation: event_gen,
                message,
            } if event_gen == generation => {
                let entry = &mut self.entries[idx];
                entry.worker = None;
                entry.visuals = Default::default();
                entry.results.clear();
                entry.truncated = false;
                entry.coverage = None;
                if self.current.is_some_and(|(key, _)| key == doc_key) {
                    self.current = None;
                }
                if self.header == Some(doc_key) {
                    self.header = None;
                }
                entry.state = DocState::Failed(search_failure(&message, cx));
                if entry.from_cold {
                    cold_pool_action = Some((true, entry.shared.clone()));
                }
                advance_queue = true;
            }
            Event::Results {
                generation: event_gen,
                window,
                provisional,
                ..
            } if event_gen == generation => {
                let entry = &mut self.entries[idx];
                let before = entry.rows_height();
                entry.truncated = window.truncated;
                entry.coverage = window.coverage;
                entry.results = window.results;
                let new_len = entry.results.len();
                if !provisional {
                    entry.state = DocState::Done;
                    if entry.from_cold || new_len == 0 {
                        entry.worker = None;
                        entry.visuals = Default::default();
                    } else {
                        entry.visuals = visuals.unwrap_or_default();
                    }
                    if entry.from_cold {
                        cold_pool_action = Some((entry.protected, entry.shared.clone()));
                    }
                    advance_queue = true;
                } else {
                    entry.visuals = visuals.unwrap_or_default();
                }
                self.hold_rows(idx, before, cx);
                if let Some((cur_key, cur_idx)) = self.current
                    && cur_key == doc_key
                    && cur_idx >= new_len
                {
                    self.current = new_len.checked_sub(1).map(|last| (doc_key, last));
                }
                // Gently select the first match in the document where the search started,
                // never yanking the reader into another tab automatically.
                if Some(doc_key) == self.origin {
                    if self.current.is_none()
                        && let Some(first) = self.entries[idx].results.first()
                        && let Some(viewer) = self.origin_viewer.take()
                    {
                        self.current = Some((doc_key, 0));
                        auto_jump_origin = Some((viewer, first.page_number as usize));
                    }
                    if !provisional {
                        self.origin_viewer = None;
                    }
                }
            }
            _ => {}
        }

        if let Some((clear_now, shared)) = cold_pool_action {
            if clear_now {
                if let Some(id) = shared.as_ref().map(|weak| weak.entity_id()) {
                    self.drop_retained_cold_pool(id);
                }
                Self::clear_cold_pool(&shared, cx);
            } else if let Some(shared) = shared.as_ref().and_then(WeakEntity::upgrade) {
                self.retain_cold_pool(&shared, cx);
            }
        }
        if advance_queue {
            self.pump_queue(cx);
        }
        if let Some((viewer_weak, page)) = auto_jump_origin {
            cx.defer(move |cx| {
                if let Some(viewer) = viewer_weak.upgrade() {
                    viewer.update(cx, |viewer, cx| {
                        if viewer.pane_visible
                            && viewer.search_visible()
                            && viewer.in_all_search()
                            && viewer.doc_key(cx) == Some(doc_key)
                            && AllSearch::try_entity(cx).is_some_and(|all| {
                                let state = all.read(cx);
                                state.generation == generation
                                    && state.current == Some((doc_key, 0))
                            })
                        {
                            viewer.jump_to_all_match_here(page, cx);
                        }
                    });
                }
            });
        }
        cx.notify();
    }

    /// Eviction does not detach the shared document. Retire its search
    /// subscription once the last warm split has released its reader.
    pub(super) fn on_evicted(shared: Entity<SharedDocument>, cx: &mut App) {
        let Some(all) = Self::try_entity(cx) else {
            return;
        };
        let key = DocKey::Shared(shared.entity_id());
        cx.defer(move |cx| {
            if session::workspaces(cx).into_iter().any(|handle| {
                handle.read(cx).is_ok_and(|ws| {
                    ws.agent_tabs().1.into_iter().any(|(_, _, _, view)| {
                        let viewer = view.read(cx);
                        viewer.document.is_some() && viewer.doc_key(cx) == Some(key)
                    })
                })
            }) {
                return;
            }
            all.update(cx, |state, cx| {
                if let Some(entry) = state.entries.iter_mut().find(|entry| entry.key == key) {
                    entry.from_cold = true;
                    if entry.state == DocState::Searching {
                        // Completion (or cancellation) handles cold pools.
                        return;
                    }
                    entry.cancel_worker();
                    entry.visuals = Default::default();
                }
                state.drop_retained_cold_pool(shared.entity_id());
                shared.update(cx, |doc, _| doc.search.clear());
            });
        });
    }

    /// Synchronously cancels and purges a closed document from `AllSearch` when its
    /// last view closes (freeing the concurrency slot immediately and dropping any
    /// protected excerpts), or rebinds the viewer weak handle when another split stays open.
    pub(super) fn on_viewer_closed(
        closed_key: DocKey,
        closed_viewer: EntityId,
        last_view: bool,
        cx: &mut App,
    ) {
        let Some(entity) = Self::try_entity(cx) else {
            return;
        };
        Self::reconcile_consumers(cx);
        if last_view {
            entity.update(cx, |state, cx| {
                if let DocKey::Shared(id) = closed_key {
                    state.drop_retained_cold_pool(id);
                }
                if let Some(pos) = state.entries.iter().position(|e| e.key == closed_key) {
                    state.entries[pos].cancel_worker();
                    state.entries.remove(pos);
                    state.membership_changed = true;
                    state.cut.clear();
                    if state.current.is_some_and(|(key, _)| key == closed_key) {
                        state.current = None;
                    }
                    if state.header == Some(closed_key) {
                        state.header = None;
                    }
                    if state.origin == Some(closed_key) {
                        state.origin = None;
                    }
                    state.pump_queue(cx);
                    cx.notify();
                }
            });
            return;
        }
        let needs_rebind = entity
            .read(cx)
            .entries
            .iter()
            .any(|entry| entry.key == closed_key && entry.viewer.entity_id() == closed_viewer);
        if needs_rebind {
            cx.defer(move |cx| {
                let replacement = session::workspaces(cx).into_iter().find_map(|handle| {
                    let workspace = handle.read(cx).ok()?;
                    workspace
                        .agent_tabs()
                        .1
                        .into_iter()
                        .find_map(|(_, _, _, viewer)| {
                            let v = viewer.read(cx);
                            (v.doc_key(cx) == Some(closed_key)
                                && viewer.entity_id() != closed_viewer)
                                .then(|| (viewer.downgrade(), v.document.is_some()))
                        })
                });
                if let Some((next_viewer, warm)) = replacement {
                    entity.update(cx, |state, _| {
                        if let Some(entry) = state.entries.iter_mut().find(|e| e.key == closed_key)
                        {
                            entry.viewer = next_viewer;
                            if warm {
                                entry.from_cold = false;
                            }
                        }
                    });
                }
            });
        }
    }

    /// Inspect workspaces after pane changes settle, outside their update callbacks.
    pub(super) fn reconcile_consumers(cx: &mut App) {
        let Some(entity) = Self::try_entity(cx) else {
            return;
        };
        cx.defer(move |cx| {
            let any_visible_all = session::workspaces(cx).into_iter().any(|handle| {
                handle.read(cx).is_ok_and(|workspace| {
                    workspace
                        .agent_tabs()
                        .1
                        .into_iter()
                        .any(|(_, _, _, viewer)| {
                            let v = viewer.read(cx);
                            v.pane_visible
                                && ((v.search_visible() && v.in_all_search())
                                    || v.tab
                                        .pending_all_jump
                                        .as_ref()
                                        .is_some_and(|jump| jump.live_query(cx).is_some()))
                        })
                })
            });
            if any_visible_all || session::workspaces(cx).is_empty() {
                entity.update(cx, |all, cx| {
                    let mut resumed = false;
                    for entry in &mut all.entries {
                        if entry.state == DocState::Deferred {
                            entry.state = DocState::Queued;
                            resumed = true;
                        }
                    }
                    if resumed {
                        all.pump_queue(cx);
                        cx.notify();
                    }
                });
            } else {
                entity.update(cx, |all, cx| {
                    all.origin_viewer = None;
                    if all.is_searching() {
                        all.cancel_run(cx);
                    }
                });
            }
        });
    }

    /// Removes entries whose underlying document/viewer has been closed.
    fn prune_closed(&mut self) -> bool {
        let before = self.entries.len();
        for entry in &mut self.entries {
            if !entry.is_alive() {
                entry.cancel_worker();
            }
        }
        self.entries.retain(DocEntry::is_alive);
        if self
            .current
            .is_some_and(|(key, _)| !self.entries.iter().any(|e| e.key == key))
        {
            self.current = None;
        }
        if self
            .header
            .is_some_and(|key| !self.entries.iter().any(|e| e.key == key))
        {
            self.header = None;
        }
        let removed = self.entries.len() != before;
        if removed {
            self.membership_changed = true;
            self.cut.clear();
        }
        removed
    }

    /// Activates the window and tab owning `doc_key`, switches its Search panel
    /// to `All` scope, and jumps to `hit_page` (or records a pending jump if cold).
    fn activate_target(pending: PendingAllJump, focus_list: bool, cx: &mut App) {
        let Some(query_text) = pending.live_query(cx) else {
            return;
        };
        let doc_key = pending.doc_key;
        let hit_page = pending.page;
        let workspaces = session::workspaces(cx);
        let front_id = session::front(cx).map(|h| h.window_id());
        // Rank candidates: active pane in front window > front window > active pane > any.
        let mut best: Option<(
            u8,
            crate::workspace::window::WorkspaceHandle,
            String,
            Entity<Viewer>,
        )> = None;
        for handle in workspaces {
            let Ok(workspace) = handle.read(cx) else {
                continue;
            };
            let is_front = front_id == Some(handle.window_id());
            let (active_tab, tabs) = workspace.agent_tabs();
            let active_tab = active_tab.cloned();
            let candidates: Vec<(String, bool, Entity<Viewer>)> = tabs
                .into_iter()
                .map(|(tab_id, _, is_pane_active, viewer)| {
                    (tab_id.clone(), is_pane_active, viewer.clone())
                })
                .collect();
            for (tab_id, is_pane_active, viewer) in candidates {
                if viewer.read(cx).doc_key(cx) != Some(doc_key) {
                    continue;
                }
                let is_active_tab = active_tab.as_deref() == Some(tab_id.as_str());
                let rank = match (is_front, is_active_tab, is_pane_active) {
                    (true, true, _) => 4,
                    (true, false, true) => 3,
                    (true, false, false) => 2,
                    (false, _, true) => 1,
                    (false, _, false) => 0,
                };
                if best
                    .as_ref()
                    .is_none_or(|(best_rank, _, _, _)| rank > *best_rank)
                {
                    best = Some((rank, handle, tab_id, viewer));
                }
            }
        }

        if let Some((_, handle, tab_id, target_viewer)) = best {
            let _ = handle.update(cx, |workspace, window, cx| {
                session::activate_if_inactive(window);
                workspace.activate_tab(&tab_id, window, cx);
                target_viewer.update(cx, |viewer, cx| {
                    if viewer.document.is_some() {
                        viewer.sync_all_search_panel(&query_text, focus_list, window, cx);
                        viewer.jump_to_all_match_here(hit_page, cx);
                    } else {
                        viewer.tab.pending_all_jump = Some(pending);
                    }
                });
            });
            return;
        }

        // Fallback: standalone viewer test without `WorkspaceWindow`, or closed document.
        let Some(all_entity) = Self::try_entity(cx) else {
            return;
        };
        let fallback_viewer = all_entity.read(cx).entries.iter().find_map(|entry| {
            (entry.key == doc_key)
                .then_some(&entry.viewer)
                .and_then(WeakEntity::upgrade)
        });
        if let Some(viewer) = fallback_viewer
            && viewer.read(cx).doc_key(cx) == Some(doc_key)
        {
            viewer.update(cx, |viewer, cx| {
                viewer.jump_to_all_match_here(hit_page, cx);
            });
            return;
        }
        // Document was closed: prune stale entry cleanly.
        all_entity.update(cx, |all, cx| {
            if let Some(pos) = all.entries.iter().position(|e| e.key == doc_key) {
                all.entries[pos].cancel_worker();
                all.entries.remove(pos);
                all.cut.clear();
            }
            if all.current.is_some_and(|(key, _)| key == doc_key) {
                all.current = None;
            }
            if all.header == Some(doc_key) {
                all.header = None;
            }
            cx.notify();
        });
    }
}

/// Info needed to search a cold tab without waking its tile cache.
pub(super) struct ColdSearchInfo {
    pub title: String,
    pub source: search::Source,
    pub revision: String,
}

fn record_cut(all: Entity<AllSearch>, key: String) -> impl FnOnce(bool, usize, &mut App) -> bool {
    move |cut, _, cx| {
        all.update(cx, |state, _| {
            if cut {
                state.cut.insert(key)
            } else {
                state.cut.remove(&key)
            }
        })
    }
}

impl Viewer {
    pub(super) fn search_scope(&self) -> SearchScope {
        self.tab
            .sidebar
            .as_ref()
            .map_or(SearchScope::Current, |sidebar| sidebar.search_scope)
    }

    pub(super) fn in_all_search(&self) -> bool {
        self.search_scope() == SearchScope::All
    }

    pub(super) fn doc_key(&self, cx: &App) -> Option<DocKey> {
        if let Some(shared) = self.owner() {
            return Some(DocKey::Shared(shared.entity_id()));
        }
        if self.document.is_some()
            || self.is_cold()
            || self.options.file.is_some()
            || self.has_password_dialog()
            || matches!(self.status, Status::Opening | Status::Failed(_))
        {
            return Some(DocKey::Viewer(self.self_entity_id(cx)?));
        }
        None
    }

    /// Reads the `EntityId` of a standalone viewer when `tab.shared` is absent.
    /// Set once when `Viewer` enters All-Documents search or via `tab.viewer_id`.
    fn self_entity_id(&self, _cx: &App) -> Option<EntityId> {
        self.tab.viewer_id
    }

    pub(super) fn remember_viewer_id(&mut self, cx: &Context<Self>) {
        if self.tab.viewer_id.is_none() {
            self.tab.viewer_id = Some(cx.entity_id());
        }
    }

    pub(super) fn ensure_all_search_observed(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<AllSearch> {
        self.remember_viewer_id(cx);
        let all = AllSearch::entity(cx);
        if let Some(sidebar) = &mut self.tab.sidebar
            && sidebar.all_search_obs.is_none()
        {
            let mut committed = all.read(cx).raw_query.clone();
            sidebar.all_search_obs = Some(cx.observe(&all, move |viewer, all, cx| {
                if all.read(cx).raw_query != committed {
                    let next = all.read(cx).raw_query.clone();
                    if let Some(sidebar) = &mut viewer.tab.sidebar {
                        let field_text = sidebar
                            .query
                            .as_ref()
                            .map_or(sidebar.text.as_str(), |q| q.read(cx).text());
                        if field_text == committed {
                            sidebar.text.clone_from(&next);
                            if let Some(field) = &sidebar.query {
                                field.update(cx, |f, cx| f.sync_text(&next, false, None, cx));
                            }
                        }
                    }
                    committed = next;
                }
                cx.notify();
            }));
        }
        all
    }

    /// Leave the shared list without submitting the field. The caller chooses the new query.
    pub(super) fn leave_all_search(&mut self, cx: &mut Context<Self>) {
        if let Some(sidebar) = &mut self.tab.sidebar {
            sidebar.search_scope = SearchScope::Current;
            sidebar.all_search_obs = None;
            sidebar.all_reveal = false;
            AllSearch::reconcile_consumers(cx);
        }
    }

    /// Switches between "This document" and "All open" search scopes.
    pub(in crate::viewport) fn set_search_scope(
        &mut self,
        scope: SearchScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_scope() == scope {
            return;
        }
        self.remember_viewer_id(cx);
        let Some(sidebar) = &mut self.tab.sidebar else {
            return;
        };
        if let Some(query) = &sidebar.query {
            sidebar.text = query.read(cx).text().to_owned();
        }
        let text = sidebar.text.clone();
        match scope {
            SearchScope::All => {
                sidebar.search_scope = scope;
                let current_flags = sidebar
                    .found
                    .as_ref()
                    .map(|f| (f.query.match_case, f.query.whole_word, f.query.use_regex));
                let all = self.ensure_all_search_observed(cx);
                let (match_case, whole_word, use_regex) = current_flags.unwrap_or_else(|| {
                    let q = &all.read(cx).query;
                    (q.match_case, q.whole_word, q.use_regex)
                });
                let resolved = resolve(&text, use_regex);
                if resolved.is_empty() {
                    let existing = all.read(cx).raw_query.clone();
                    if !existing.is_empty() {
                        self.sync_query_field_text(&existing, window, cx);
                    }
                } else {
                    let already_matches = {
                        let state = all.read(cx);
                        state.query.text == resolved
                            && state.query.match_case == match_case
                            && state.query.whole_word == whole_word
                            && state.query.use_regex == use_regex
                            && state.error.is_none()
                            && !(state.cancelled && state.total_hits() == 0)
                            && (!state.entries.is_empty() || state.is_searching())
                    };
                    if !already_matches {
                        let origin_key = self.doc_key(cx);
                        let origin_viewer = cx.entity().downgrade();
                        all.update(cx, |state, cx| {
                            state.start_search(
                                Query {
                                    text: resolved,
                                    match_case,
                                    whole_word,
                                    use_regex,
                                },
                                text,
                                origin_key,
                                origin_viewer,
                                cx,
                            );
                        });
                    }
                }
            }
            SearchScope::Current => {
                self.leave_all_search(cx);
                let resolved = resolve(&text, self.found().is_some_and(|f| f.query.use_regex));
                let needs_run = self.found().map_or(!resolved.is_empty(), |found| {
                    found.query.text != resolved || found.error.is_some()
                });
                if needs_run {
                    self.run_search(&text, cx);
                }
            }
        }
        self.search_visibility_changed(cx);
        cx.notify();
    }

    fn sync_query_field_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sidebar) = &mut self.tab.sidebar else {
            return;
        };
        sidebar.text = text.to_owned();
        if let Some(query) = sidebar.query.clone()
            && query.read(cx).text() != text
        {
            query.update(cx, |field, cx| field.set_text(text, window, cx));
        }
    }

    /// Ensures this tab's sidebar is open on Search in `All` scope with the shared query.
    pub(super) fn sync_all_search_panel(
        &mut self,
        query_text: &str,
        focus_list: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab
            .sidebar
            .get_or_insert_with(|| super::tab::Sidebar::new(String::new(), cx))
            .search_scope = SearchScope::All;
        self.focus_search(window, cx);
        self.search_visibility_changed(cx);
        self.ensure_all_search_observed(cx);
        self.sync_query_field_text(query_text, window, cx);
        self.reveal_current_all_row(cx);
        if focus_list && let Some(sidebar) = &self.tab.sidebar {
            window.focus(&sidebar.focuses.list, cx);
        }
        cx.notify();
    }

    pub(super) fn jump_to_all_match_here(&mut self, page: usize, cx: &mut Context<Self>) {
        let total_pages = self.pages().len();
        if total_pages == 0 || page == 0 || page > total_pages {
            return;
        }
        if let Some(sidebar) = &mut self.tab.sidebar {
            sidebar.all_reveal = true;
        }
        self.rested = false;
        self.search_jump(page, cx);
        self.reveal_current_all_row(cx);
        cx.notify();
    }

    /// Keep an opening document's search slot through protected/repair handover.
    /// The normal ready notification will supply the new source and queue it.
    pub(in crate::viewport) fn all_search_join_prepared(
        &self,
        shared: &Entity<SharedDocument>,
        cx: &mut Context<Self>,
    ) {
        let Some(all) = AllSearch::try_entity(cx) else {
            return;
        };
        let old = DocKey::Viewer(cx.entity_id());
        let new = DocKey::Shared(shared.entity_id());
        let protected = shared.read(cx).protected;
        all.update(cx, |state, cx| {
            if state.cancelled {
                return;
            }
            let Some(pos) = state.entries.iter().position(|entry| {
                entry.key == old
                    && entry.source.is_none()
                    && matches!(entry.state, DocState::Opening | DocState::Failed(_))
            }) else {
                return;
            };
            if state.origin == Some(old) {
                state.origin = Some(new);
            }
            if state.header == Some(old) {
                state.header = Some(new);
            }
            // Another view may already own the destination's search slot.
            // In that case the normal close removes only the redundant old slot.
            if !state.entries.iter().any(|entry| entry.key == new) {
                let entry = &mut state.entries[pos];
                entry.key = new;
                entry.shared = Some(shared.downgrade());
                entry.protected = protected;
                entry.state = DocState::Opening;
                state.cut.clear();
            }
            cx.notify();
        });
    }

    pub(in crate::viewport) fn all_search_open_failed(&self, cx: &mut Context<Self>) {
        let Some(all) = AllSearch::try_entity(cx) else {
            return;
        };
        let id = cx.entity_id();
        all.update(cx, |state, cx| {
            if let Some(entry) = state
                .entries
                .iter_mut()
                .find(|e| e.viewer.entity_id() == id && e.state == DocState::Opening)
            {
                entry.state = DocState::Failed(localized_search_error("unavailable", cx));
                cx.notify();
            }
        });
    }

    /// Cancels and clears stale `AllSearch` hits when this tab's document bytes
    /// are changing (reopen after Save / page edit / OCR, or cold tab invalidated).
    pub(super) fn invalidate_all_search_entry(&mut self, cx: &mut Context<Self>) {
        let Some(doc_key) = self.doc_key(cx) else {
            return;
        };
        let Some(all) = AllSearch::try_entity(cx) else {
            return;
        };
        all.update(cx, |state, cx| {
            let Some(pos) = state.entries.iter().position(|e| e.key == doc_key) else {
                return;
            };
            let clear_cold = state.entries[pos].from_cold;
            let shared = state.entries[pos].shared.clone();
            {
                let entry = &mut state.entries[pos];
                entry.cancel_worker();
                entry.results.clear();
                entry.visuals = Default::default();
                entry.truncated = false;
                entry.coverage = None;
                entry.invalidated = true;
                entry.state = DocState::Done;
            }
            if clear_cold {
                if let Some(id) = shared.as_ref().map(|weak| weak.entity_id()) {
                    state.drop_retained_cold_pool(id);
                }
                AllSearch::clear_cold_pool(&shared, cx);
            }
            if state.current.is_some_and(|(key, _)| key == doc_key) {
                state.current = None;
            }
            if state.header == Some(doc_key) {
                state.header = None;
            }
            state.cut.clear();
            state.pump_queue(cx);
            cx.notify();
        });
    }

    /// Refreshes an existing `AllSearch` entry after this viewer finishes opening or
    /// reopening a document. Returns `true` if the document's key, revision, or page
    /// source changed (invalidating stale hits and re-queuing the document).
    pub(super) fn notify_all_search_document_ready(
        &mut self,
        replaced_key: Option<DocKey>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(all) = AllSearch::try_entity(cx) else {
            return false;
        };
        let Some(new_key) = self.doc_key(cx) else {
            return false;
        };
        let Some(doc) = &self.document else {
            return false;
        };
        let new_source = doc.search_source();
        let new_revision = doc.revision.to_string();
        let shared = self.owner().cloned();
        let protected = shared.as_ref().is_some_and(|s| s.read(cx).protected);
        let new_title = {
            let shown = self.shown_title(cx);
            if !shown.is_empty() {
                shown
            } else if let Some(shared) = &shared {
                shared.read(cx).name()
            } else {
                doc.path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            }
        };
        let new_shared = shared.as_ref().map(Entity::downgrade);
        let viewer_weak = cx.entity().downgrade();
        all.update(cx, |state, cx| {
            if let DocKey::Shared(id) = new_key {
                state.drop_retained_cold_pool(id);
            }
            if let Some(DocKey::Shared(old_id)) = replaced_key {
                state.drop_retained_cold_pool(old_id);
            }
            let pos = state
                .entries
                .iter()
                .position(|e| e.key == new_key)
                .or_else(|| {
                    replaced_key.and_then(|old| state.entries.iter().position(|e| e.key == old))
                })
                .or_else(|| {
                    state.entries.iter().position(|e| {
                        e.source.is_none() && e.viewer.entity_id() == viewer_weak.entity_id()
                    })
                });
            let Some(pos) = pos else {
                return false;
            };
            let entry = &mut state.entries[pos];
            let old_key = entry.key;
            let changed = old_key != new_key
                || entry.invalidated
                || entry.revision != new_revision
                || entry
                    .source
                    .as_ref()
                    .is_none_or(|source| !same_source(source, &new_source));
            entry.from_cold = false;
            entry.viewer = viewer_weak;
            entry.title = new_title;
            entry.protected = protected;
            if !changed {
                // Cold completion releases the index subscription. Reattach only
                // when the page is warm, without repeating the document query.
                if entry.worker.is_none()
                    && !entry.results.is_empty()
                    && !state.cancelled
                    && let Ok((worker, task)) =
                        AllSearch::connect(entry, new_source, state.generation, cx)
                {
                    entry.visuals = search::visual::Visuals::connected(&worker);
                    entry.worker = Some((worker, task));
                    cx.notify();
                }
                return false;
            }
            entry.cancel_worker();
            entry.key = new_key;
            entry.shared = new_shared;
            entry.source = Some(new_source);
            entry.revision = new_revision;
            entry.results.clear();
            entry.visuals = Default::default();
            entry.truncated = false;
            entry.coverage = None;
            entry.invalidated = false;
            if state
                .current
                .is_some_and(|(key, _)| key == old_key || key == new_key)
            {
                state.current = None;
            }
            if state.header == Some(old_key) || state.header == Some(new_key) {
                state.header = None;
            }
            if state.origin == Some(old_key) {
                state.origin = Some(new_key);
            }
            state.cut.clear();
            if !state.query.text.is_empty() && !state.cancelled && state.error.is_none() {
                state.entries[pos].state = DocState::Deferred;
                AllSearch::reconcile_consumers(cx);
            } else {
                state.entries[pos].state = DocState::Done;
            }
            cx.notify();
            true
        })
    }

    /// Completes a cross-tab jump to a cold tab once its document finishes opening.
    pub(super) fn apply_pending_all_jump(
        &mut self,
        pending: PendingAllJump,
        cx: &mut Context<Self>,
    ) {
        self.remember_viewer_id(cx);
        let Some(query) = pending.live_query(cx) else {
            return;
        };
        if self.doc_key(cx) != Some(pending.doc_key)
            || self
                .document
                .as_ref()
                .is_none_or(|doc| doc.revision.as_ref() != pending.revision)
        {
            return;
        }
        let sidebar = self
            .tab
            .sidebar
            .get_or_insert_with(|| super::tab::Sidebar::new(String::new(), cx));
        sidebar.panel = Panel::Search;
        sidebar.search_scope = SearchScope::All;
        sidebar.text = query;
        if let Some(field) = &sidebar.query {
            field.update(cx, |f, cx| f.sync_text(&sidebar.text, false, None, cx));
        }
        self.turn_sidebar(true, cx);
        self.search_visibility_changed(cx);
        self.ensure_all_search_observed(cx);
        self.tab.anchor = None;
        self.jump_to_all_match_here(pending.page, cx);
    }

    pub(super) fn run_all_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let all = self.ensure_all_search_observed(cx);
        let options = all.read(cx).query.clone();
        let origin_key = self.doc_key(cx);
        let origin_viewer = cx.entity().downgrade();
        let resolved = resolve(query, options.use_regex);
        if let Some(sidebar) = &mut self.tab.sidebar {
            sidebar.all_reveal = false;
        }
        all.update(cx, |state, cx| {
            state.start_search(
                Query {
                    text: resolved,
                    ..options
                },
                query.to_owned(),
                origin_key,
                origin_viewer,
                cx,
            );
        });
        cx.notify();
    }

    pub(super) fn submit_all_search(
        &mut self,
        text: String,
        forward: bool,
        cx: &mut Context<Self>,
    ) {
        let needs_run = AllSearch::try_entity(cx).is_none_or(|all| {
            let state = all.read(cx);
            state.query.text != resolve(&text, state.query.use_regex)
                || state.error.is_some()
                || (state.cancelled && state.total_hits() == 0)
                || (state.entries.is_empty() && !state.is_searching())
        });
        if needs_run {
            self.run_all_search(&text, cx);
        } else {
            // Discovery reads workspace tabs, so wait until the action releases its workspace.
            let origin = cx.entity().downgrade();
            let all = AllSearch::entity(cx);
            let generation = all.read(cx).generation;
            cx.defer(move |cx| {
                let state = all.read(cx);
                if generation != state.generation || state.pending_scan {
                    return;
                }
                let docs = collect_open_documents(&origin, cx);
                let changed = state.membership_changed
                    || docs.len() != state.entries.len()
                    || docs
                        .iter()
                        .any(|doc| !state.entries.iter().any(|e| e.key == doc.key));
                if let Some(view) = origin.upgrade() {
                    view.update(cx, |v, cx| {
                        if v.in_all_search() {
                            if changed {
                                v.run_all_search(&text, cx);
                            } else {
                                v.step_all_match(forward, cx);
                            }
                        }
                    });
                }
            });
        }
    }

    pub(super) fn cancel_all_search_run(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(all) = AllSearch::try_entity(cx) else {
            return false;
        };
        all.update(cx, |state, cx| state.cancel_run(cx))
    }

    pub(super) fn toggle_all_option(&mut self, option: usize, cx: &mut Context<Self>) {
        let all = self.ensure_all_search_observed(cx);
        all.update(cx, |state, _| {
            let flag = match option {
                0 => &mut state.query.match_case,
                1 => &mut state.query.whole_word,
                _ => &mut state.query.use_regex,
            };
            *flag = !*flag;
        });
        let text = self
            .tab
            .sidebar
            .as_ref()
            .map(|s| s.text.clone())
            .unwrap_or_default();
        if !text.is_empty() {
            self.run_all_search(&text, cx);
        }
        cx.notify();
    }

    pub(super) fn all_search_is_running(&self, cx: &App) -> bool {
        AllSearch::try_entity(cx).is_some_and(|all| all.read(cx).is_searching())
    }

    pub(super) fn can_step_all_match(&self, cx: &App) -> bool {
        self.document.is_some()
            && !self.keeping_start_while_opening(cx)
            && !self.scan_open()
            && self.controls.dialog_kind().is_none()
            && !self.converting()
            && AllSearch::try_entity(cx).is_some_and(|all| all.read(cx).can_step())
    }

    pub(super) fn step_all_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.can_step_all_match(cx) {
            return;
        }
        let Some(all) = AllSearch::try_entity(cx) else {
            return;
        };
        let target = all.update(cx, |state, cx| {
            if state.prune_closed() {
                cx.notify();
            }
            step_hit(&state.entries, state.current, forward)
        });
        if let Some((doc_key, hit_idx)) = target {
            self.select_all_hit(doc_key, hit_idx, false, cx);
        }
    }

    pub(super) fn select_all_hit(
        &mut self,
        doc_key: DocKey,
        hit_idx: usize,
        focus_list: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(all) = AllSearch::try_entity(cx) else {
            return;
        };
        let info = all.update(cx, |state, cx| {
            let entry = state.entries.iter_mut().find(|e| e.key == doc_key)?;
            let hit = entry.results.get(hit_idx)?;
            let page = hit.page_number as usize;
            let ordinal = hit.match_index;
            entry.folded = false;
            state.current = Some((doc_key, hit_idx));
            state.origin_viewer = None;
            state.header = None;
            let pending = PendingAllJump {
                doc_key,
                page,
                generation: state.generation,
                index: hit_idx,
                revision: entry.revision.clone(),
            };
            cx.notify();
            Some((page, ordinal, pending))
        });
        let Some((page, ordinal, pending)) = info else {
            return;
        };
        self.record(json!({"event": "search-all-current", "page": page, "ordinal": ordinal}));
        if self.doc_key(cx) == Some(doc_key) && self.document.is_some() {
            self.jump_to_all_match_here(page, cx);
        } else {
            self.reveal_current_all_row(cx);
            cx.defer(move |cx| {
                AllSearch::activate_target(pending, focus_list, cx);
            });
        }
    }

    fn fold_all_doc(&mut self, doc_key: DocKey, fold: bool, cx: &mut Context<Self>) {
        let Some(all) = AllSearch::try_entity(cx) else {
            return;
        };
        all.update(cx, |state, cx| {
            if let Some(entry) = state.entries.iter_mut().find(|e| e.key == doc_key) {
                entry.folded = fold;
                if fold {
                    state.header = Some(doc_key);
                }
                cx.notify();
            }
        });
        self.reveal_all_row(doc_key, None, cx);
    }

    fn reveal_current_all_row(&self, cx: &App) {
        let Some(all) = AllSearch::try_entity(cx) else {
            return;
        };
        let state = all.read(cx);
        let Some((doc_key, hit_idx)) = state.current else {
            return;
        };
        self.reveal_all_row(doc_key, Some(hit_idx), cx);
    }

    fn reveal_all_row(&self, target_doc: DocKey, target_hit: Option<usize>, cx: &App) {
        let Some(sidebar) = self.tab.sidebar.as_ref() else {
            return;
        };
        let Some(all) = AllSearch::try_entity(cx) else {
            return;
        };
        let entries = &all.read(cx).entries;
        let Some((top, row_height, total)) = row_vertical_span(entries, target_doc, target_hit)
        else {
            return;
        };
        let scale = sidebar.focuses.rows_scale.get();
        let handle = &sidebar.focuses.scroll;
        let height = f32::from(handle.bounds().size.height);
        if height <= 0. {
            return;
        }
        let max_scroll = (total * scale - height).max(0.);
        let scrolled = (-f32::from(handle.offset().y)).clamp(0., max_scroll);
        let row_top = top * scale;
        let row_bottom = (top + row_height) * scale;
        let next = if row_top < scrolled {
            row_top
        } else if row_bottom > scrolled + height {
            row_bottom - height
        } else {
            return;
        };
        handle.set_offset(gpui::point(px(0.), px(-next.clamp(0., max_scroll))));
    }

    pub(super) fn all_list_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.keystroke.modifiers.modified() && event.keystroke.key.as_str() == "escape" {
            self.cancel_all_search_run(cx);
            self.focus_search(window, cx);
            cx.stop_propagation();
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        let Some(all) = AllSearch::try_entity(cx) else {
            return;
        };
        enum ListAction {
            FocusDoc(DocKey),
            SelectHit(DocKey, usize),
            Fold(DocKey, bool),
            Noop,
        }
        let key = event.keystroke.key.as_str();
        let action = {
            let state = all.read(cx);
            let Some(here) = nav_current(&state.entries, state.header, state.current) else {
                return;
            };
            let doc_idx = match here {
                NavPos::Doc(d) | NavPos::Hit(d, _) => d,
            };
            let doc_key = state.entries[doc_idx].key;
            let folded = state.entries[doc_idx].folded;
            let to_action = |pos: NavPos| match pos {
                NavPos::Doc(d) => ListAction::FocusDoc(state.entries[d].key),
                NavPos::Hit(d, h) => ListAction::SelectHit(state.entries[d].key, h),
            };
            match key {
                "down" => nav_next(&state.entries, here).map_or(ListAction::Noop, to_action),
                "up" => nav_prev(&state.entries, here).map_or(ListAction::Noop, to_action),
                "left" => ListAction::Fold(doc_key, true),
                "right" => ListAction::Fold(doc_key, false),
                "home" => nav_home(&state.entries).map_or(ListAction::Noop, to_action),
                "end" => nav_end(&state.entries).map_or(ListAction::Noop, to_action),
                "enter" | "space" => match here {
                    NavPos::Doc(_) => ListAction::Fold(doc_key, !folded),
                    NavPos::Hit(d, h) => ListAction::SelectHit(state.entries[d].key, h),
                },
                _ => return,
            }
        };
        match action {
            ListAction::FocusDoc(key) => {
                all.update(cx, |state, cx| {
                    state.header = Some(key);
                    cx.notify();
                });
                self.reveal_all_row(key, None, cx);
            }
            ListAction::SelectHit(key, hit_idx) => {
                self.select_all_hit(key, hit_idx, true, cx);
            }
            ListAction::Fold(key, fold) => {
                self.fold_all_doc(key, fold, cx);
            }
            ListAction::Noop => {}
        }
        cx.stop_propagation();
    }

    /// Calls `f` with the active search marks for THIS viewer's document,
    /// transparently serving either single-document or all-documents search.
    pub(super) fn with_search_marks<R>(&self, cx: &App, f: impl FnOnce(&[Mark<'_>]) -> R) -> R {
        if self.in_all_search() {
            if let Some(doc_key) = self.doc_key(cx)
                && let Some(all) = AllSearch::try_entity(cx)
            {
                let state = all.read(cx);
                if let Some(entry) = state.entries.iter().find(|e| e.key == doc_key) {
                    let marks: Vec<Mark<'_>> = (0..entry.results.len())
                        .filter_map(|idx| {
                            entry.mark(&state.query, idx, state.current == Some((doc_key, idx)))
                        })
                        .collect();
                    return f(&marks);
                }
            }
            return f(&[]);
        }
        let marks = self.search_marks();
        f(&marks)
    }

    pub(super) fn has_active_search_marks(&self, cx: &App) -> bool {
        if self.in_all_search() {
            self.doc_key(cx).is_some_and(|key| {
                AllSearch::try_entity(cx).is_some_and(|all| {
                    all.read(cx)
                        .entries
                        .iter()
                        .any(|e| e.key == key && !e.results.is_empty())
                })
            })
        } else {
            self.found().is_some()
        }
    }

    /// Scope switcher ("This document" / "All open") rendered beneath the search options row.
    pub(super) fn search_scope_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let strings = active.strings.clone();
        let scope = self.search_scope();
        let entity = cx.entity();
        let segmented = SegmentedControl::new(
            "search-scope",
            strings.text("search.scopeLabel").to_owned(),
            vec![
                SegmentOption::new(
                    SearchScope::Current,
                    strings.text("search.scopeCurrent").to_owned(),
                ),
                SegmentOption::new(SearchScope::All, strings.text("search.scopeAll").to_owned()),
            ],
            scope,
        )
        .on_change(move |next, window, cx| {
            entity.update(cx, |viewer, cx| {
                viewer.set_search_scope(next, window, cx);
                if let Some(query) = viewer.tab.sidebar.as_ref().and_then(|s| s.query.clone()) {
                    window.focus(&query.focus_handle(cx), cx);
                }
            });
        });
        crate::ui::panel::control(segmented)
            .max_w_full()
            .into_any_element()
    }

    /// Results area when searching across all open documents.
    pub(super) fn all_search_results(
        &self,
        ring: bool,
        column: crate::ui::panel::Column,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let (scale, strings) = (Look::of(cx).scale(window), active.strings.clone());
        let empty = |voice, icon, title: &str, description: String| {
            Some(
                div()
                    .id("search-status")
                    .message(voice, format!("{title}. {description}"))
                    .debug_selector(|| "search-status".into())
                    .flex_1()
                    .min_h_0()
                    .child(results::empty_state(
                        icon,
                        title,
                        description,
                        theme,
                        scale,
                        column,
                    ))
                    .map(crate::ui::scroll_y)
                    .into_any_element(),
            )
        };
        let Some(all_entity) = AllSearch::try_entity(cx) else {
            return empty(
                Voice::Quiet,
                "ph:magnifying-glass",
                strings.text("searchResults.enterSearchTerm"),
                strings.text("searchResults.enterSearchAllHint").to_owned(),
            );
        };
        let (
            query_text,
            searching,
            cancelled,
            error,
            total_hits,
            matching_docs,
            total_docs,
            done_docs,
            any_errors,
            any_truncated,
            any_incomplete,
            summary_cut,
        ) = {
            let state = all_entity.read(cx);
            (
                state.query.text.clone(),
                state.is_searching(),
                state.cancelled,
                state.error.clone(),
                state.total_hits(),
                state.matching_docs(),
                state.entries.len(),
                state.finished_docs(),
                state.any_errors(),
                state.any_truncated(),
                state.any_incomplete_text(),
                state.cut.contains("summary"),
            )
        };
        if query_text.is_empty() {
            return empty(
                Voice::Quiet,
                "ph:magnifying-glass",
                strings.text("searchResults.enterSearchTerm"),
                strings.text("searchResults.enterSearchAllHint").to_owned(),
            );
        }
        if !searching && let Some(error) = error {
            return empty(
                Voice::Alert,
                "ph:warning",
                strings.text("searchResults.error"),
                error,
            );
        }
        if !searching && !cancelled && total_hits == 0 && !any_errors && !any_incomplete {
            return empty(
                Voice::Status,
                "ph:magnifying-glass",
                strings.text("searchResults.noResults"),
                strings.text("searchResults.noResultsHint").to_owned(),
            );
        }

        let summary = if searching && total_hits == 0 {
            strings.text("searchResults.searching").to_owned()
        } else if total_hits == 0
            && any_errors
            && all_entity
                .read(cx)
                .entries
                .iter()
                .all(|entry| matches!(entry.state, DocState::Failed(_)))
        {
            strings.text("searchResults.error").to_owned()
        } else if (cancelled || any_incomplete || any_errors) && total_hits == 0 {
            strings.text("searchResults.noResultsInCoverage").to_owned()
        } else {
            format!(
                "{} {} {}",
                strings.count("searchResults.resultCount", total_hits),
                strings.count("searchResults.inDocuments", matching_docs),
                strings
                    .text("searchResults.forQuery")
                    .replace("{query}", &query_text)
            )
        };
        let progress = (searching && total_docs > 0).then_some((done_docs, total_docs));
        let (id, voice) = if searching {
            ("search-status-running", Voice::Quiet)
        } else {
            ("search-status", Voice::Status)
        };
        let header = div()
            .id(id)
            .message(voice, summary.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(tokens::SPACE_MD * scale))
            .h(px(tokens::CONTROL_HEIGHT_MD * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .text_size(px(tokens::TEXT_SIZE_META * scale))
            .text_color(theme.muted)
            .child(
                div()
                    .id("search-summary")
                    .debug_selector(|| "search-summary".into())
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(summary_cut, |d| d.app_tooltip(summary.clone(), ""))
                    .child(results::cut_probe(
                        vec![(summary.clone().into(), 0..0)],
                        1,
                        record_cut(all_entity.clone(), "summary".into()),
                    ))
                    .child(summary),
            )
            .when_some(progress, |header, (done, total)| {
                header.child(
                    div().flex_none().child(
                        strings
                            .text("searchResults.documentsProgress")
                            .replace("{processed}", &done.min(total).to_string())
                            .replace("{total}", &total.to_string()),
                    ),
                )
            });

        let truncated_notice = any_truncated.then(|| {
            strings
                .text("searchResults.documentTruncatedNotice")
                .replace("{limit}", &search::RESULT_LIMIT.to_string())
        });
        let incomplete_notice = (!searching && any_incomplete)
            .then(|| strings.text("searchResults.incompleteText").to_owned());
        let show_progress = searching && self.search_loading.is_shown();
        let fraction = if show_progress {
            progress.map_or(0., |(done, total)| {
                (done as f32 / total.max(1) as f32).min(1.)
            })
        } else {
            0.
        };
        let any_silent = (all_entity.read(cx).entries.iter()).any(DocEntry::is_silent);
        let has_rows = total_hits > 0 || any_errors || any_silent;
        Some(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(header)
                .when_some(truncated_notice, |panel, note| {
                    panel.child(
                        div()
                            .flex_none()
                            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                            .py(px(tokens::SPACE_2XL * scale))
                            .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                            .text_color(theme.dimmed)
                            .whitespace_normal()
                            .child(note),
                    )
                })
                .when_some(incomplete_notice, |panel, text| {
                    panel.child(
                        div()
                            .id("search-incomplete")
                            .message(Voice::Status, text.clone())
                            .debug_selector(|| "search-incomplete".into())
                            .flex_none()
                            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                            .py(px(tokens::SPACE_2XL * scale))
                            .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(text),
                    )
                })
                .child(
                    div()
                        .flex_none()
                        .h(px(3. * scale))
                        .when(show_progress, |bar| bar.bg(theme.border))
                        .child(ui::motion::glide(
                            div().h_full().bg(theme.primary),
                            "search-fill",
                            fraction,
                            |fill, fraction| fill.w(gpui::relative(fraction)),
                        )),
                )
                .when(has_rows, |panel| {
                    panel.child(self.all_result_rows(&all_entity, ring, &strings, theme, scale, cx))
                })
                .into_any_element(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn all_result_rows(
        &self,
        all_entity: &Entity<AllSearch>,
        ring: bool,
        strings: &Strings,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(sidebar) = self.tab.sidebar.as_ref() else {
            return div().into_any_element();
        };
        sidebar.focuses.rows_scale.set(scale);
        let handle = sidebar.focuses.scroll.clone();
        let list_focus = sidebar.focuses.list.clone();
        let height = match f32::from(handle.bounds().size.height) {
            h if h > 0. => h,
            _ => 1200.,
        };
        let (total_hits, rows, total) = {
            let state = all_entity.read(cx);
            let total_hits = state.total_hits();
            let total = total_height(&state.entries);
            let scrolled =
                (-f32::from(handle.offset().y)).clamp(0., (total * scale - height).max(0.));
            let (rows, _) = visible_rows(&state.entries, scale, scrolled, height, OVERSCAN);
            (total_hits, rows, total)
        };
        let built: Vec<AnyElement> = rows
            .iter()
            .map(|&(row, top)| {
                let content = match row {
                    AllRow::Doc {
                        doc_idx,
                        count,
                        truncated,
                    } => self.all_doc_row(
                        all_entity, doc_idx, count, truncated, ring, strings, theme, scale, cx,
                    ),
                    AllRow::Hit { doc_idx, hit_idx } => self.all_hit_row(
                        all_entity, doc_idx, hit_idx, ring, strings, theme, scale, cx,
                    ),
                    AllRow::DocError { doc_idx } => {
                        self.all_error_row(all_entity, doc_idx, theme, scale, cx)
                    }
                };
                div()
                    .absolute()
                    .top(px(top * scale))
                    .left_0()
                    .right_0()
                    .h(px(row.height() * scale))
                    .child(content)
                    .into_any_element()
            })
            .collect();
        let entity = cx.entity();
        div()
            .on_children_prepainted(move |bounds, _, cx| {
                entity.update(cx, |viewer, _| {
                    if let Some(list) = bounds.first() {
                        viewer.sidebar_bounds.insert("search-results", *list);
                    }
                });
            })
            .id("search-results")
            .role(Role::List)
            .aria_label(
                strings
                    .text("documentSourceSidebar.searchPlaceholder")
                    .to_owned(),
            )
            .aria_size_of_set(total_hits)
            .track_focus(&list_focus)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .on_key_down(cx.listener(Self::list_key))
            .child(crate::ui::panel::list(
                "search-results-rows",
                &handle,
                div()
                    .relative()
                    .w_full()
                    .h(px(total * scale))
                    .children(built),
            ))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn all_doc_row(
        &self,
        all_entity: &Entity<AllSearch>,
        doc_idx: usize,
        count: usize,
        truncated: bool,
        ring: bool,
        strings: &Strings,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cut_key = format!("doc-{doc_idx}");
        let (doc_key, open, cursor, title, is_cut) = {
            let state = all_entity.read(cx);
            let entry = &state.entries[doc_idx];
            (
                entry.key,
                !entry.folded,
                state.header == Some(entry.key),
                entry.title.clone(),
                state.cut.contains(&cut_key),
            )
        };
        let count_badge = if truncated {
            format!("{count}+")
        } else {
            count.to_string()
        };
        let a11y_label = format!(
            "{title}: {}",
            strings.count("searchResults.resultCount", count)
        );
        let muted: Hsla = theme.bg_muted;
        let list_focus = self
            .tab
            .sidebar
            .as_ref()
            .map(|sidebar| sidebar.focuses.list.clone());
        div()
            .id(("search-all-doc", doc_idx))
            .debug_selector(move || format!("search-all-doc-{doc_idx}"))
            .role(Role::Button)
            .aria_label(a11y_label)
            .aria_expanded(open)
            .when(cursor, |row| row.aria_active_descendant())
            .size_full()
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_MD * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .border_2()
            .border_color(gpui::transparent_black())
            .when(cursor && ring, |row| row.border_color(theme.primary))
            .rounded(px(tokens::CONTROL_RADIUS))
            .bg(muted)
            .control_states(theme.bar, false)
            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text)
            .child(ui::motion::caret(
                svg()
                    .size(px(tokens::ICON_SIZE_XS * scale))
                    .flex_none()
                    .text_color(theme.dimmed),
                open,
            ))
            .child(
                svg()
                    .path("ph:file")
                    .size(px(tokens::ICON_SIZE_XS * scale))
                    .flex_none()
                    .text_color(theme.muted),
            )
            .child(
                div()
                    .id(("search-all-doc-title", doc_idx))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(is_cut, |d| d.app_tooltip(title.clone(), ""))
                    .child(results::cut_probe(
                        vec![(title.clone().into(), 0..0)],
                        1,
                        record_cut(all_entity.clone(), cut_key),
                    ))
                    .child(title),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(tokens::TEXT_SIZE_META * scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted)
                    .child(count_badge),
            )
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if let Some(focus) = &list_focus {
                    window.focus(focus, cx);
                }
            })
            .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                viewer.fold_all_doc(doc_key, open, cx);
            }))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn all_hit_row(
        &self,
        all_entity: &Entity<AllSearch>,
        doc_idx: usize,
        hit_idx: usize,
        ring: bool,
        strings: &Strings,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = all_entity.read(cx);
        let entry = &state.entries[doc_idx];
        let doc_key = entry.key;
        let doc_title = &entry.title;
        let hit = &entry.results[hit_idx];
        let current = state.current == Some((doc_key, hit_idx));
        let cursor = current && state.header.is_none();
        let flat_pos = state.entries[..doc_idx]
            .iter()
            .map(|e| e.results.len())
            .sum::<usize>()
            + hit_idx;
        let key = format!("all-hit-{flat_pos}");
        let dark = cx.global::<Settings>().active.dark;
        let palette = ui::contrast::palette(dark);
        #[expect(clippy::disallowed_methods, reason = "to move: colour")]
        let highlight: Hsla = rgba(if current {
            palette.search_highlight_current_bg
        } else {
            palette.document_search_result_highlight_bg
        })
        .into();
        let page = strings
            .text("searchResults.page")
            .replace("{page}", &hit.page_number.to_string());
        let match_label = strings
            .text("searchResults.match")
            .replace("{index}", &(hit.page_match_index + 1).to_string());
        let subtitle = format!("{page} · {match_label}");
        let (excerpt, matched) = results::preview(&hit.excerpt);
        let list_focus = self
            .tab
            .sidebar
            .as_ref()
            .map(|sidebar| sidebar.focuses.list.clone());
        crate::ui::panel::row(
            ("search-all-hit", flat_pos),
            &theme,
            current,
            cursor && ring,
        )
        .debug_selector(move || format!("search-all-hit-{doc_idx}-{hit_idx}"))
        .role(Role::ListItem)
        .aria_label(format!("{doc_title}, {page}, {match_label}: {excerpt}"))
        .aria_selected(current)
        .aria_position_in_set(flat_pos)
        .when(cursor, |row| row.aria_active_descendant())
        .flex_col()
        .gap(px(tokens::SPACE_SM * scale))
        .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
        .py(px(tokens::SPACE_2XL * scale))
        .map(ui::navigation_cursor)
        .child(
            div()
                .flex_none()
                .text_size(px(tokens::TEXT_SIZE_META * scale))
                .line_height(px(16. * scale))
                .text_color(if current { theme.primary } else { theme.muted })
                .child(subtitle),
        )
        .child(results::preview_element(
            div().id(("search-all-excerpt", flat_pos)),
            (excerpt, matched),
            highlight,
            theme,
            scale,
            state.cut.contains(&key),
            record_cut(all_entity.clone(), key),
        ))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if let Some(focus) = &list_focus {
                window.focus(focus, cx);
            }
        })
        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
            viewer.select_all_hit(doc_key, hit_idx, false, cx);
        }))
        .into_any_element()
    }

    fn all_error_row(
        &self,
        all_entity: &Entity<AllSearch>,
        doc_idx: usize,
        theme: Theme,
        scale: f32,
        cx: &App,
    ) -> AnyElement {
        let state = all_entity.read(cx);
        let entry = &state.entries[doc_idx];
        let title = entry.title.clone();
        let strings = &cx.global::<Settings>().active.strings;
        let is_silent = entry.is_silent();
        let error = match &entry.state {
            _ if is_silent => strings
                .text("errors.workspace.driveSilentFileDescription")
                .replace("{fileName}", &format!("\u{2068}{title}\u{2069}")),
            DocState::Failed(msg) => msg.clone(),
            DocState::Opening => strings.text("emptyState.openingDocument").to_owned(),
            _ => String::new(),
        };
        div()
            .id(("search-all-doc-error", doc_idx))
            .debug_selector(move || format!("search-all-doc-error-{doc_idx}"))
            .role(Role::ListItem)
            .aria_label(format!("{title}: {error}"))
            .when(is_silent, |row| row.app_tooltip(error.clone(), ""))
            .size_full()
            .flex()
            .items_start()
            .gap(px(tokens::SPACE_MD * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .py(px(tokens::SPACE_2XL * scale))
            .child(
                svg()
                    .path(if is_silent || entry.state == DocState::Opening {
                        "ph:magnifying-glass"
                    } else {
                        "ph:warning"
                    })
                    .size(px(tokens::ICON_SIZE_SM * scale))
                    .flex_none()
                    .text_color(theme.muted),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(tokens::SPACE_2XS * scale))
                    .when(!is_silent, |lines| {
                        lines.child(
                            div()
                                .truncate()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(title),
                        )
                    })
                    .child(
                        div()
                            .text_ellipsis()
                            .line_clamp(if is_silent { 2 } else { 1 })
                            .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                            .text_color(theme.muted)
                            .child(error),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layout::PageBox,
        viewport::find::tests::hit,
        workspace::{
            document::SharedDocument,
            session::{self, tests::test_session},
            window::{self, Seed},
        },
    };
    use std::sync::atomic::Ordering;

    fn sample_page_box() -> PageBox {
        PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        }
    }

    fn make_pdf_seed(
        dir: &std::path::Path,
        name: &str,
        pages: usize,
        cx: &mut App,
    ) -> (
        Entity<SharedDocument>,
        Seed,
        impl Fn() -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> + use<>,
    ) {
        let path = dir.join(name);
        std::fs::write(&path, format!("%PDF-1.4\n% {name}\n")).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let opened = cx
            .global::<session::Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![sample_page_box(); pages]);
        let shared = cx.new(|cx| {
            let mut doc = SharedDocument::new(path, revision.clone(), None, cx);
            doc.set_total_pages(pages);
            doc
        });
        let requests = shared.update(cx, |doc, _| doc.search.observe_requests(&revision));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        (shared, seed, requests)
    }

    fn deliver_results(
        doc_key: DocKey,
        results: Vec<Hit>,
        truncated: bool,
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let all = AllSearch::entity(cx);
            let generation = all.read(cx).generation;
            all.update(cx, |state, cx| {
                state.on_event(
                    generation,
                    doc_key,
                    Event::Results {
                        generation,
                        window: search::Window {
                            results,
                            truncated,
                            page_count: 4,
                            coverage: None,
                        },
                        elapsed: Default::default(),
                        provisional: false,
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn hidden_save_refreshes_only_on_return_without_repeating_the_first_jump(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (shared, requests) = cx.update(|cx| {
            let options = test_session(cx);
            let (doc, seed, requests) = make_pdf_seed(dir.path(), "long.pdf", 24, cx);
            window::open(options, vec![seed], None, cx);
            (doc, requests)
        });
        cx.run_until_parked();
        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let view = cx.read(|cx| win.read(cx).unwrap().agent_tabs().1[0].3.clone());
        let key = DocKey::Shared(shared.entity_id());
        win.update(cx, |_, window, cx| {
            view.update(cx, |v, cx| {
                v.focus_search(window, cx);
                v.set_search_scope(SearchScope::All, window, cx);
                v.run_search("target", cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert!(requests().is_some());
        deliver_results(key, vec![hit(2, 0, 0, "target")], false, cx);
        assert_eq!(cx.read(|cx| view.read(cx).page), 2);
        win.update(cx, |_, window, cx| {
            view.update(cx, |v, cx| {
                v.toggle_sidebar(window, cx);
                v.sidebar_jump(20, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        let revision = crate::engine::file_revision(&dir.path().join("long.pdf")).unwrap();
        for hidden in [true, false] {
            let next =
                cx.update(|cx| shared.update(cx, |doc, _| doc.search.observe_requests(&revision)));
            shared.update(cx, |doc, cx| {
                doc.commit_moved(crate::history::pages::PageMap::touch(24, &[0]).unwrap(), cx);
            });
            cx.run_until_parked();
            assert!(!cx.read(|cx| view.read(cx).reopening()));
            if hidden {
                assert!(next().is_none());
                assert_eq!(cx.read(|cx| view.read(cx).page), 20);
                win.update(cx, |_, window, cx| {
                    view.update(cx, |v, cx| v.toggle_sidebar(window, cx))
                })
                .unwrap();
                cx.run_until_parked();
            }
            assert!(next().is_some());
            deliver_results(key, vec![hit(3, 0, 0, "target")], false, cx);
            cx.read(|cx| {
                assert_eq!(view.read(cx).page, 20);
                assert_eq!(
                    AllSearch::try_entity(cx).unwrap().read(cx).entries[0].results[0].page_number,
                    3
                );
            });
        }
    }

    #[gpui::test]
    fn resubmit_discovers_new_books_but_stepping_keeps_the_snapshot(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (options, a, requests) = cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let options = test_session(cx);
            let (a, seed, requests) = make_pdf_seed(dir.path(), "a.pdf", 3, cx);
            window::open(options.clone(), vec![seed], None, cx);
            (options, a, requests)
        });
        cx.run_until_parked();
        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let view = cx.read(|cx| win.read(cx).unwrap().agent_tabs().1[0].3.clone());
        let submit = |cx: &mut gpui::TestAppContext| {
            win.update(cx, |_, window, cx| {
                window.activate_window();
                view.update(cx, |v, cx| {
                    v.focus_search(window, cx);
                    v.set_search_scope(SearchScope::All, window, cx);
                    v.sync_query_field_text("target", window, cx);
                    v.submit_search(true, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
        };
        submit(cx);
        let key = DocKey::Shared(a.entity_id());
        // A caret submits a changed field. F3 below steps the existing snapshot.
        for (button, old, new) in [
            ("search-next", "target", "second"),
            ("search-previous", "second", "third"),
        ] {
            deliver_results(key, vec![hit(1, 0, 0, old)], false, cx);
            let mut ui = gpui::VisualTestContext::from_window(win.window(), cx);
            ui.update(|w, cx| view.update(cx, |v, cx| v.sync_query_field_text(new, w, cx)));
            ui.run_until_parked();
            let point = ui.read(|cx| view.read(cx).sidebar_bounds[button].center());
            ui.simulate_click(point, gpui::Modifiers::none());
            ui.run_until_parked();
            ui.read(|cx| assert_eq!(AllSearch::try_entity(cx).unwrap().read(cx).query.text, new));
        }
        submit(cx);
        assert!(requests().is_some());
        while requests().is_some() {}
        deliver_results(key, vec![], false, cx);
        let mut added = Vec::new();
        for name in ["b.pdf", "c.pdf"] {
            let (doc, req) = cx.update(|cx| {
                let (doc, seed, req) = make_pdf_seed(dir.path(), name, 3, cx);
                window::open(options.clone(), vec![seed], None, cx);
                (doc, req)
            });
            cx.run_until_parked();
            cx.update(|cx| view.update(cx, |v, cx| v.step_match(true, cx)));
            cx.run_until_parked();
            assert!(req().is_none());
            assert!(requests().is_none());
            submit(cx);
            assert!(requests().is_some());
            deliver_results(key, vec![hit(1, 0, 0, "target")], false, cx);
            added.push((doc, req));
            for (doc, _) in &added {
                deliver_results(
                    DocKey::Shared(doc.entity_id()),
                    vec![hit(2, 0, 0, "target")],
                    false,
                    cx,
                );
            }
            assert!(added.last().unwrap().1().is_some());
            assert_eq!(
                cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).total_hits()),
                added.len() + 1
            );
        }
        let last = cx.read(|cx| *session::workspaces(cx).last().unwrap());
        last.update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::Close), cx)
        })
        .unwrap();
        cx.run_until_parked();
        submit(cx);
        assert!(requests().is_some());
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).entries.len()),
            2
        );
    }

    #[gpui::test]
    fn closing_a_linked_search_pane_and_transferring_the_survivor(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let req = cx.update(|cx| {
            let options = test_session(cx);
            let (_, seed, req) = make_pdf_seed(dir.path(), "linked.pdf", 3, cx);
            window::open(options, vec![seed, Seed::blank()], None, cx);
            req
        });
        cx.run_until_parked();
        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let (id, view) = cx.read(|cx| {
            let (id, _, _, view) = win.read(cx).unwrap().agent_tabs().1[0];
            (id.clone(), view.clone())
        });
        for keep in [false, true] {
            win.update(cx, |ws, window, cx| {
                ws.activate_tab(&id, window, cx);
                if keep {
                    view.update(cx, |v, cx| {
                        v.focus_search(window, cx);
                        v.set_search_scope(SearchScope::All, window, cx);
                    });
                }
                ws.choose_split_for_test(crate::workspace::layout::Direction::Right, window, cx);
            })
            .unwrap();
            cx.run_until_parked();
            win.update(cx, |ws, window, cx| {
                let (active, tabs) = ws.agent_tabs();
                assert_eq!(tabs.len(), 3);
                let other = tabs.iter().find(|t| Some(t.0) == active).unwrap().3;
                assert_ne!(other.entity_id(), view.entity_id());
                other.update(cx, |v, cx| {
                    v.focus_search(window, cx);
                    v.set_search_scope(SearchScope::All, window, cx);
                    v.run_search(if keep { "second" } else { "first" }, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
            let mut stop = req().unwrap();
            while let Some(newer) = req() {
                stop = newer;
            }
            win.update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(crate::shell::commands::Close), cx)
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(cx.read(|cx| win.read(cx).unwrap().agent_tabs().1.len()), 2);
            assert_eq!(stop.load(Ordering::Relaxed), !keep);
            if keep {
                win.update(cx, |ws, window, cx| {
                    ws.transfer(&id, window::Target::NewWindow, window, cx)
                })
                .unwrap();
                cx.run_until_parked();
                let dest = cx.read(|cx| {
                    session::workspaces(cx)
                        .into_iter()
                        .find(|w| w.window_id() != win.window_id())
                        .unwrap()
                });
                assert!(!stop.load(Ordering::Relaxed));
                dest.update(cx, |ws, window, cx| {
                    let moved = ws.agent_tabs().1[0].3;
                    assert!(moved.read(cx).focus_handle(cx).contains_focused(window, cx));
                    moved.update(cx, |v, cx| {
                        assert!(v.in_all_search() && v.search_visible());
                        v.toggle_sidebar(window, cx);
                    });
                })
                .unwrap();
                cx.run_until_parked();
                assert!(stop.load(Ordering::Relaxed));
            }
        }
    }

    #[gpui::test]
    fn all_rows_groups_matching_docs_respects_folding_and_places_errors_last(
        cx: &mut gpui::TestAppContext,
    ) {
        let sample = tempfile::NamedTempFile::new().unwrap();
        let grant = crate::application::grant::Grant::acquire(sample.path().to_owned()).unwrap();
        let (k0, k1, k2, k3) = cx.update(|cx| {
            (
                DocKey::Viewer(cx.new(|_| ()).entity_id()),
                DocKey::Viewer(cx.new(|_| ()).entity_id()),
                DocKey::Viewer(cx.new(|_| ()).entity_id()),
                DocKey::Viewer(cx.new(|_| ()).entity_id()),
            )
        });
        let mk =
            |key: DocKey, title: &str, results: Vec<Hit>, state: DocState, folded: bool| DocEntry {
                key,
                title: title.into(),
                source: Some(search::Source::Pdf {
                    grant: grant.clone(),
                    pages: 2,
                }),
                revision: "rev".into(),
                shared: None,
                viewer: WeakEntity::new_invalid(),
                results,
                visuals: Default::default(),
                truncated: false,
                coverage: None,
                state,
                folded,
                from_cold: false,
                protected: false,
                invalidated: false,
                waited: None,
                worker: None,
            };
        let entries = vec![
            mk(k0, "empty.pdf", vec![], DocState::Done, false),
            mk(
                k1,
                "broken.pdf",
                vec![],
                DocState::Failed("Reopen".into()),
                false,
            ),
            mk(
                k2,
                "alpha.pdf",
                vec![hit(1, 0, 0, "Row"), hit(2, 1, 0, "Row")],
                DocState::Done,
                false,
            ),
            mk(
                k3,
                "beta.pdf",
                vec![hit(1, 0, 0, "Row")],
                DocState::Done,
                true,
            ),
        ];
        let (rows, total) = all_rows(&entries);
        let kinds: Vec<AllRow> = rows.into_iter().map(|(row, _)| row).collect();
        assert_eq!(
            kinds,
            vec![
                AllRow::Doc {
                    doc_idx: 2,
                    count: 2,
                    truncated: false,
                },
                AllRow::Hit {
                    doc_idx: 2,
                    hit_idx: 0,
                },
                AllRow::Hit {
                    doc_idx: 2,
                    hit_idx: 1,
                },
                AllRow::Doc {
                    doc_idx: 3,
                    count: 1,
                    truncated: false,
                },
                AllRow::DocError { doc_idx: 1 },
            ]
        );
        assert_eq!(total, DOC_ROW * 2. + HIT_ROW * 2. + ERROR_ROW);
        assert_eq!(total_height(&entries), total);
        // End must skip trailing documents without matches, including failed ones.
        let mut entries = entries;
        entries.rotate_left(2);
        assert_eq!(nav_end(&entries), Some(NavPos::Hit(0, 1)));
    }

    #[gpui::test]
    fn all_documents_search_finds_across_tabs_and_windows_deduplicates_and_steps(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (alpha, beta, gamma, req_a, req_b, req_c) = cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let options = test_session(cx);
            let (alpha, seed_a, req_a) = make_pdf_seed(dir.path(), "alpha.pdf", 3, cx);
            let (beta, seed_b, req_b) = make_pdf_seed(dir.path(), "beta.pdf", 4, cx);
            let (gamma, seed_c, req_c) = make_pdf_seed(dir.path(), "gamma.pdf", 2, cx);
            // A linked second tab for alpha.pdf must be deduplicated; blank Start must be skipped.
            let linked_opened = cx
                .global::<session::Session>()
                .readers
                .inert_pdf_pages(dir.path().join("alpha.pdf"), vec![sample_page_box(); 3]);
            let mut linked_a = Seed::opened(Ok(linked_opened));
            linked_a.tab.shared = Some(alpha.clone());
            window::open(
                options.clone(),
                vec![seed_a, seed_b, linked_a, Seed::blank()],
                None,
                cx,
            );
            window::open(options, vec![seed_c], None, cx);
            (alpha, beta, gamma, req_a, req_b, req_c)
        });
        cx.run_until_parked();

        let windows = cx.read(session::workspaces);
        assert_eq!(windows.len(), 2);
        let win1 = windows[0];
        let win2 = windows[1];
        let tabs1: Vec<(String, Entity<Viewer>)> = cx.read(|cx| {
            win1.read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .map(|(id, _, _, v)| (id.clone(), v.clone()))
                .collect()
        });
        let tabs2: Vec<(String, Entity<Viewer>)> = cx.read(|cx| {
            win2.read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .map(|(id, _, _, v)| (id.clone(), v.clone()))
                .collect()
        });
        let (tab_a_id, view_a) = tabs1[0].clone();
        let (tab_b_id, view_b) = tabs1[1].clone();
        let (tab_c_id, view_c) = tabs2[0].clone();

        // Start from Tab A in Window 1, switch Search scope to All open, and search "target".
        win1.update(cx, |ws, window, cx| {
            ws.activate_tab(&tab_a_id, window, cx);
            view_a.update(cx, |v, cx| {
                v.focus_search(window, cx);
                v.set_search_scope(SearchScope::All, window, cx);
                v.run_search("target", cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        let key_a = DocKey::Shared(alpha.entity_id());
        let key_b = DocKey::Shared(beta.entity_id());
        let key_c = DocKey::Shared(gamma.entity_id());

        // Deduplicated to 3 documents (alpha first, then beta, then gamma), bounded concurrency = 2.
        let (keys, states): (Vec<DocKey>, Vec<DocState>) = cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let s = all.read(cx);
            (
                s.entries.iter().map(|e| e.key).collect(),
                s.entries.iter().map(|e| e.state.clone()).collect(),
            )
        });
        assert_eq!(keys, vec![key_a, key_b, key_c]);
        let limit = max_concurrent_searches();
        assert_eq!(
            states.iter().filter(|s| **s == DocState::Searching).count(),
            limit
        );
        assert!(req_a().is_some(), "alpha.pdf search started");

        // Deliver results for alpha.pdf (2 hits on pages 1 and 3) -> gently selects hit 0 on alpha
        // and pumps the queued 3rd document.
        deliver_results(
            key_a,
            vec![hit(1, 0, 0, "target"), hit(3, 1, 0, "target")],
            false,
            cx,
        );
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_a, 0))
        );
        assert_eq!(
            cx.read(|cx| win1.read(cx).unwrap().agent_tabs().0.cloned()),
            Some(tab_a_id.clone())
        );
        assert_eq!(
            cx.read(|cx| view_a.read(cx).with_search_marks(cx, |m| m.len())),
            2
        );

        // Deliver results for beta.pdf (1 hit on page 4) and gamma.pdf (2 hits on pages 1 and 2).
        deliver_results(key_b, vec![hit(4, 0, 0, "target")], false, cx);
        let _ = req_b();
        let _ = req_c();
        deliver_results(
            key_c,
            vec![hit(1, 0, 0, "target"), hit(2, 1, 0, "target")],
            false,
            cx,
        );
        assert!(!cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).is_searching()));

        let next = if cfg!(target_os = "macos") {
            "cmd-g"
        } else {
            "f3"
        };
        let prev = if cfg!(target_os = "macos") {
            "cmd-shift-g"
        } else {
            "shift-f3"
        };

        // Step 1: alpha hit 1 (page 3, stays in Tab A).
        cx.simulate_keystrokes(win1.window(), next);
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_a, 1))
        );
        assert_eq!(cx.read(|cx| view_a.read(cx).page), 3);

        // Step 2: crosses into Tab B (beta.pdf, page 4), activates Tab B with All scope & mark.
        cx.simulate_keystrokes(win1.window(), next);
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_b, 0))
        );
        assert_eq!(
            cx.read(|cx| win1.read(cx).unwrap().agent_tabs().0.cloned()),
            Some(tab_b_id.clone())
        );
        assert_eq!(cx.read(|cx| view_b.read(cx).page), 4);
        assert!(cx.read(|cx| view_b.read(cx).in_all_search()));
        assert_eq!(
            cx.read(|cx| view_b.read(cx).with_search_marks(cx, |m| m.len())),
            1
        );

        // Step 3: crosses into Window 2 / Tab C (gamma.pdf, page 1).
        cx.simulate_keystrokes(win1.window(), next);
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_c, 0))
        );
        assert_eq!(
            cx.read(|cx| win2.read(cx).unwrap().agent_tabs().0.cloned()),
            Some(tab_c_id.clone())
        );
        assert_eq!(cx.read(|cx| view_c.read(cx).page), 1);
        assert_eq!(
            cx.read(|cx| view_c.read(cx).with_search_marks(cx, |m| m.len())),
            2
        );

        // Step 4 -> Tab C page 2; Step 5 -> wraps cleanly back to Tab A page 1.
        cx.simulate_keystrokes(win2.window(), next);
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view_c.read(cx).page), 2);
        cx.simulate_keystrokes(win2.window(), next);
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_a, 0))
        );
        assert_eq!(
            cx.read(|cx| win1.read(cx).unwrap().agent_tabs().0.cloned()),
            Some(tab_a_id.clone())
        );
        assert_eq!(cx.read(|cx| view_a.read(cx).page), 1);

        // Previous wraps backward from alpha hit 0 to gamma hit 1 (Window 2, page 2).
        cx.simulate_keystrokes(win1.window(), prev);
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_c, 1))
        );
        assert_eq!(cx.read(|cx| view_c.read(cx).page), 2);

        // New shared queries update idle fields verbatim but leave an edit alone.
        let submit = |text: &str, cx: &mut gpui::TestAppContext| {
            win2.update(cx, |_, window, cx| {
                view_c.update(cx, |v, cx| {
                    v.sync_query_field_text(text, window, cx);
                    v.submit_search(true, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
        };
        submit(r#"" target ""#, cx);
        let field = cx.read(|cx| {
            view_a
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .query
                .clone()
                .unwrap()
        });
        assert_eq!(
            cx.read(|cx| field.read(cx).text().to_owned()),
            r#"" target ""#
        );
        win1.update(cx, |_, window, cx| {
            field.update(cx, |f, cx| f.set_text("draft", window, cx))
        })
        .unwrap();
        submit("next", cx);
        assert_eq!(cx.read(|cx| field.read(cx).text().to_owned()), "draft");
    }

    #[gpui::test]
    fn all_documents_search_cancels_workers_isolates_errors_and_searches_cold_tabs(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (ok_doc, cold_doc, req_ok, req_cold) = cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let options = test_session(cx);
            let (ok_doc, seed_ok, req_ok) = make_pdf_seed(dir.path(), "ok.pdf", 2, cx);
            let (cold_doc, seed_cold, req_cold) = make_pdf_seed(dir.path(), "cold.pdf", 3, cx);
            window::open(options, vec![seed_ok, seed_cold], None, cx);
            (ok_doc, cold_doc, req_ok, req_cold)
        });
        cx.run_until_parked();

        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let tabs: Vec<(String, Entity<Viewer>)> = cx.read(|cx| {
            win.read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .map(|(id, _, _, v)| (id.clone(), v.clone()))
                .collect()
        });
        let (tab_ok_id, view_ok) = tabs[0].clone();
        let (_tab_cold_id, view_cold) = tabs[1].clone();

        // Release the background tab cold and confirm it stays searchable without waking first.
        win.update(cx, |ws, window, cx| {
            ws.activate_tab(&tab_ok_id, window, cx);
            view_cold.update(cx, |v, cx| assert!(v.release_cold(cx)));
            assert!(view_cold.read(cx).document.is_none());
            view_ok.update(cx, |v, cx| {
                v.focus_search(window, cx);
                v.set_search_scope(SearchScope::All, window, cx);
                v.run_search("needle", cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        assert!(
            cx.read(|cx| view_cold.read(cx).document.is_none()),
            "searching a cold tab must not wake its tile cache"
        );
        if crate::jobs::host_tier() != crate::jobs::HostTier::Low {
            let warm = req_ok().expect("opening Search warms the current document");
            assert!(warm.load(Ordering::Relaxed), "scope change stops warmup");
        }
        let stop_ok = req_ok().expect("ok.pdf worker started");
        assert!(!stop_ok.load(Ordering::Relaxed));
        let stop_cold = req_cold();
        if max_concurrent_searches() >= 2 {
            assert!(stop_cold.is_some(), "cold.pdf worker started");
        }

        // Cancelling stops every running document worker.
        win.update(cx, |_, _, cx| {
            view_ok.update(cx, |v, cx| assert!(v.cancel_search_run(cx)));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(stop_ok.load(Ordering::Relaxed));
        if let Some(stop_cold) = stop_cold {
            assert!(stop_cold.load(Ordering::Relaxed));
        }

        if max_concurrent_searches() >= 2 {
            assert!(!cx.read(|cx| cold_doc.read(cx).search.has_worker()));
        }
        let revision = crate::engine::file_revision(&dir.path().join("cold.pdf")).unwrap();
        let req_cold =
            cx.update(|cx| cold_doc.update(cx, |doc, _| doc.search.observe_requests(&revision)));

        // Run again: cold.pdf fails while ok.pdf succeeds -> ok.pdf results stay usable.
        win.update(cx, |_, _, cx| {
            view_ok.update(cx, |v, cx| v.run_search("needle", cx));
        })
        .unwrap();
        cx.run_until_parked();
        let _ = req_ok();

        let key_ok = DocKey::Shared(ok_doc.entity_id());
        let key_cold = DocKey::Shared(cold_doc.entity_id());
        deliver_results(key_ok, vec![hit(2, 0, 0, "needle")], false, cx);
        assert!(
            req_cold().is_some(),
            "cold.pdf worker starts without waking its tile cache"
        );
        assert!(cx.read(|cx| view_cold.read(cx).document.is_none()));
        cx.update(|cx| {
            let all = AllSearch::entity(cx);
            let generation = all.read(cx).generation;
            all.update(cx, |state, cx| {
                state.on_event(
                    generation,
                    key_cold,
                    Event::Results {
                        generation,
                        provisional: true,
                        elapsed: Default::default(),
                        window: search::Window {
                            results: vec![hit(1, 0, 0, "needle")],
                            truncated: false,
                            page_count: 3,
                            coverage: None,
                        },
                    },
                    cx,
                );
                assert_eq!(state.total_hits(), 2);
                let query = "(?x)SEARCH_PRIVATE_MARKER#end";
                let diagnostic = regex::Regex::new(&format!(r"\b({query})\b")).unwrap_err();
                let exported = crate::app_log::capture_export(|| {
                    state.on_event(
                        generation,
                        key_cold,
                        Event::Failed {
                            generation,
                            message: crate::engine::Error::new("invalid-request", diagnostic),
                        },
                        cx,
                    );
                });
                assert!(!exported.contains("SEARCH_PRIVATE_MARKER"), "{exported}");
            });
        });
        cx.run_until_parked();

        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let state = all.read(cx);
            assert_eq!(state.total_hits(), 1);
            assert!(state.any_errors());
            assert_eq!(state.current, Some((key_ok, 0)));
        });

        // Switching back to Current scope leaves AllSearch isolated and restores per-doc scope.
        win.update(cx, |_, window, cx| {
            view_ok.update(cx, |v, cx| {
                v.set_search_scope(SearchScope::Current, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!cx.read(|cx| view_ok.read(cx).in_all_search()));

        // Switching away from the only visible All open panel stops its work.
        win.update(cx, |_, window, cx| {
            view_ok.update(cx, |v, cx| {
                v.set_search_scope(SearchScope::All, window, cx);
                v.run_search("another", cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| view_ok.read(cx).all_search_is_running(cx)));
        win.update(cx, |ws, window, cx| {
            ws.activate_tab(&tabs[1].0, window, cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).cancelled));
    }

    #[gpui::test]
    fn all_documents_search_keyboard_nav_folds_docs_steps_across_tabs_and_prunes_closed(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (doc_a, doc_b, req_a, req_b) = cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let options = test_session(cx);
            let (doc_a, seed_a, req_a) = make_pdf_seed(dir.path(), "first.pdf", 2, cx);
            let (doc_b, seed_b, req_b) = make_pdf_seed(dir.path(), "second.pdf", 3, cx);
            window::open(options, vec![seed_a, seed_b], None, cx);
            (doc_a, doc_b, req_a, req_b)
        });
        cx.run_until_parked();

        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let tabs: Vec<(String, Entity<Viewer>)> = cx.read(|cx| {
            win.read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .map(|(id, _, _, v)| (id.clone(), v.clone()))
                .collect()
        });
        let (tab_a_id, view_a) = tabs[0].clone();
        let (tab_b_id, view_b) = tabs[1].clone();

        win.update(cx, |ws, window, cx| {
            ws.activate_tab(&tab_a_id, window, cx);
            view_a.update(cx, |v, cx| {
                v.focus_search(window, cx);
                v.set_search_scope(SearchScope::All, window, cx);
                v.run_search("word", cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let _ = req_a();
        let _ = req_b();

        let key_a = DocKey::Shared(doc_a.entity_id());
        let key_b = DocKey::Shared(doc_b.entity_id());
        deliver_results(key_a, vec![hit(1, 0, 0, "word")], false, cx);
        deliver_results(
            key_b,
            vec![hit(2, 0, 0, "word"), hit(3, 1, 0, "word")],
            false,
            cx,
        );

        // Focus the All-Documents result list and fold/unfold with Left/Right, then step Down into Tab B.
        win.update(cx, |_, window, cx| {
            let list_focus = view_a
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .focuses
                .list
                .clone();
            window.focus(&list_focus, cx);
        })
        .unwrap();
        cx.run_until_parked();

        // Left folds doc A and places cursor on doc A's header.
        cx.simulate_keystrokes(win.window(), "left");
        cx.run_until_parked();
        assert!(cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).entries[0].folded));
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).header),
            Some(key_a)
        );

        // Right unfolds doc A; Down -> hit(0,0), Down -> doc B header, Down -> hit(1,0) in Tab B!
        cx.simulate_keystrokes(win.window(), "right");
        cx.run_until_parked();
        assert!(!cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).entries[0].folded));

        cx.simulate_keystrokes(win.window(), "down");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_a, 0))
        );

        cx.simulate_keystrokes(win.window(), "down");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).header),
            Some(key_b)
        );

        cx.simulate_keystrokes(win.window(), "down");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_b, 0))
        );
        assert_eq!(
            cx.read(|cx| win.read(cx).unwrap().agent_tabs().0.cloned()),
            Some(tab_b_id.clone())
        );
        assert_eq!(cx.read(|cx| view_b.read(cx).page), 2);

        // Pressing Down once more stays in Tab B's focused results list and moves to page 3!
        cx.simulate_keystrokes(win.window(), "down");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_b, 1))
        );
        assert_eq!(cx.read(|cx| view_b.read(cx).page), 3);

        // A pending jump to the selected hit can still land after a wake.
        let pending = cx.read(|cx| PendingAllJump {
            doc_key: key_b,
            page: 3,
            index: 1,
            generation: AllSearch::try_entity(cx).unwrap().read(cx).generation,
            revision: view_b
                .read(cx)
                .document
                .as_ref()
                .unwrap()
                .revision
                .to_string(),
        });
        win.update(cx, |_, _, cx| {
            view_b.update(cx, |v, cx| {
                v.jump_to_all_match_here(1, cx);
                v.apply_pending_all_jump(pending.clone(), cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view_b.read(cx).page), 3);

        // Verify closing/dropping an entry is pruned cleanly during stepping without panicking.
        cx.update(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let stale_key = DocKey::Viewer(cx.new(|_| ()).entity_id());
            all.update(cx, |state, _| {
                state.entries.push(DocEntry {
                    key: stale_key,
                    title: "closed.pdf".into(),
                    source: Some(search::Source::Pdf {
                        grant: crate::application::grant::Grant::acquire(
                            dir.path().join("first.pdf"),
                        )
                        .unwrap(),
                        pages: 1,
                    }),
                    revision: "rev".into(),
                    shared: None,
                    viewer: WeakEntity::new_invalid(),
                    results: vec![hit(1, 0, 0, "word")],
                    visuals: Default::default(),
                    truncated: false,
                    coverage: None,
                    state: DocState::Done,
                    folded: false,
                    from_cold: false,
                    protected: false,
                    invalidated: false,
                    waited: None,
                    worker: None,
                });
            });
        });
        win.update(cx, |_, _, cx| {
            view_b.update(cx, |v, cx| v.step_match(true, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).entries.len()),
            2,
            "stale closed entry must be pruned when stepping"
        );
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_a, 0))
        );

        // A second window can clear the search while the reader is waking.
        win.update(cx, |_, _, cx| {
            view_a.update(cx, |v, cx| v.run_search("", cx));
            view_b.update(cx, |v, cx| {
                v.jump_to_all_match_here(1, cx);
                v.apply_pending_all_jump(pending, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view_b.read(cx).page), 1);
        assert!(cx.read(|cx| {
            view_b
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .text
                .is_empty()
        }));
    }

    #[gpui::test]
    fn a_silent_drive_does_not_hold_the_search_of_other_drives(cx: &mut gpui::TestAppContext) {
        use crate::jobs::files::testing::Guard;
        use std::time::{Duration, Instant};
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let share = dir.path().join("share");
        std::fs::create_dir(&share).unwrap();
        let (docs, requests) = cx.update(|cx| {
            let options = test_session(cx);
            let (mut docs, mut seeds, mut requests) = (Vec::new(), Vec::new(), Vec::new());
            for (folder, name) in [
                (share.as_path(), "a.pdf"),
                (share.as_path(), "b.pdf"),
                (dir.path(), "c.pdf"),
            ] {
                let (doc, seed, request) = make_pdf_seed(folder, name, 3, cx);
                docs.push(doc);
                seeds.push(seed);
                requests.push(request);
            }
            window::open(options, seeds, None, cx);
            (docs, requests)
        });
        cx.run_until_parked();
        let mut lanes = Guard::new(2, Duration::from_secs(60));
        lanes.hold(share.join("held.pdf"));
        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let (tab, view) = cx.read(|cx| {
            let tab = win.read(cx).unwrap().agent_tabs().1.remove(0);
            (tab.0.clone(), tab.3.clone())
        });
        win.update(cx, |ws, window, cx| {
            ws.activate_tab(&tab, window, cx);
            view.update(cx, |v, cx| {
                v.focus_search(window, cx);
                v.set_search_scope(SearchScope::All, window, cx);
                v.run_search("target", cx);
            })
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ticks = 0;
        while requests[2]().is_none() {
            assert!(Instant::now() < deadline, "the local book still waits");
            cx.executor().advance_clock(Duration::from_millis(500));
            cx.run_until_parked();
            ticks += 1;
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ticks <= 5, "the local book waited {ticks} half seconds");
        let [first, local] = [0, 2].map(|at| DocKey::Shared(docs[at].entity_id()));
        let hits = |count| (0..count).map(|at| hit(2, at, at, "target")).collect();
        let waits = |cx: &mut gpui::TestAppContext| -> Vec<bool> {
            let all = cx.read(|cx| AllSearch::try_entity(cx).unwrap());
            cx.read(|cx| {
                all.read(cx)
                    .entries
                    .iter()
                    .map(DocEntry::is_silent)
                    .collect()
            })
        };
        assert_eq!(waits(cx), [false; 3]);
        cx.executor().advance_clock(SILENCE);
        cx.run_until_parked();
        assert_eq!(
            waits(cx),
            [true, true, false],
            "both silent books are named"
        );
        let mut ui = gpui::VisualTestContext::from_window(win.window(), cx);
        assert!(ui.debug_bounds("search-all-doc-error-0").is_some());
        deliver_results(local, hits(20), true, cx);

        // Its results stand above the book that is read, and neither the list nor the page moves.
        lanes.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while waits(cx) != [false; 3] {
            assert!(
                Instant::now() < deadline,
                "the answer of the drive is not seen"
            );
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let scroll = cx.read(|cx| {
            let sidebar = view.read(cx).tab.sidebar.as_ref().unwrap();
            sidebar.focuses.scroll.clone()
        });
        assert_eq!(f32::from(scroll.offset().y), 0.);
        deliver_results(first, hits(20), true, cx);
        let grown = |books: f32| (books * (DOC_ROW + 20. * HIT_ROW)).round();
        let scale = (win.update(cx, |_, window, cx| Look::of(cx).scale(window))).unwrap();
        assert_eq!(f32::from(scroll.offset().y).round(), -grown(scale));
        assert_eq!(cx.read(|cx| view.read(cx).page), 1);

        // Stop ends the one that still runs at once.
        let stop = std::iter::from_fn(&requests[1]).last().expect("b.pdf runs");
        win.update(cx, |_, _, cx| {
            view.update(cx, |v, cx| assert!(v.cancel_search_run(cx)));
        })
        .unwrap();
        assert!(stop.load(Ordering::Relaxed));

        // The next search starts at the top of its list.
        win.update(cx, |_, _, cx| {
            view.update(cx, |v, cx| v.run_search("other", cx));
        })
        .unwrap();
        cx.run_until_parked();
        deliver_results(local, hits(20), true, cx);
        assert_eq!(f32::from(scroll.offset().y), 0.);
    }

    #[gpui::test]
    fn all_documents_search_handles_30_open_books_with_bounded_workers_and_cold_pools(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let book_count = 30usize;
        let warm_count = 4usize;
        let (mut shareds, mut requests) = cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let options = test_session(cx);
            let mut shareds = Vec::with_capacity(book_count);
            let mut seeds = Vec::with_capacity(book_count);
            let mut requests = Vec::with_capacity(book_count);
            for i in 0..book_count {
                let (shared, seed, req) =
                    make_pdf_seed(dir.path(), &format!("book-{i:02}.pdf"), 4, cx);
                shareds.push(shared);
                seeds.push(seed);
                requests.push(req);
            }
            window::open(options, seeds, None, cx);
            (shareds, requests)
        });
        cx.run_until_parked();

        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let mut tabs: Vec<(String, Entity<Viewer>)> = cx.read(|cx| {
            win.read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .map(|(id, _, _, v)| (id.clone(), v.clone()))
                .collect()
        });
        assert_eq!(tabs.len(), book_count);
        // Start in the active book, leaving the other books in tab order.
        let active = cx.read(|cx| win.read(cx).unwrap().agent_tabs().0.cloned().unwrap());
        let index = tabs.iter().position(|(id, _)| *id == active).unwrap();
        tabs[..=index].rotate_right(1);
        shareds[..=index].rotate_right(1);
        requests[..=index].rotate_right(1);
        let view_0 = tabs[0].1.clone();

        // W22 may already have released more than 26 background books.
        win.update(cx, |_, window, cx| {
            for (_, viewer) in &tabs[warm_count..] {
                viewer.update(cx, |v, cx| {
                    if !v.is_cold() {
                        v.release_cold(cx);
                    }
                    assert!(v.is_cold());
                });
            }
            view_0.update(cx, |v, cx| {
                v.focus_search(window, cx);
                v.set_search_scope(SearchScope::All, window, cx);
                v.run_search("chapter", cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        let limit = max_concurrent_searches();
        let keys: Vec<DocKey> = shareds
            .iter()
            .map(|s| DocKey::Shared(s.entity_id()))
            .collect();
        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let s = all.read(cx);
            assert_eq!(s.entries.len(), book_count);
            assert_eq!(s.entries[0].key, keys[0]);
            let running = s
                .entries
                .iter()
                .filter(|e| matches!(e.state, DocState::Searching))
                .count();
            assert_eq!(running, limit);
        });

        let make_500_hits = || -> Vec<Hit> {
            (0..search::RESULT_LIMIT)
                .map(|h| hit((h % 4 + 1) as u32, h, 0, "chapter"))
                .collect()
        };

        // Deliver Book 1's 500 hits while Books 2..30 are still running/queued.
        let _ = requests[0]();
        deliver_results(keys[0], make_500_hits(), true, cx);

        // User must be able to step through Book 1 immediately without waiting for Books 2..30.
        assert!(cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let s = all.read(cx);
            s.is_searching() && s.can_step()
        }));
        win.update(cx, |_, _, cx| {
            view_0.update(cx, |v, cx| v.step_match(true, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((keys[0], 1))
        );

        // Finish Books 2..30, verifying bounded concurrency at every single step.
        for i in 1..book_count {
            let running = cx.read(|cx| {
                let all = AllSearch::try_entity(cx).unwrap();
                all.read(cx)
                    .entries
                    .iter()
                    .filter(|e| matches!(e.state, DocState::Searching))
                    .count()
            });
            assert!(
                running <= limit,
                "concurrent workers ({running}) exceeded limit ({limit}) at book {i}"
            );
            let _ = requests[i]();
            deliver_results(keys[i], make_500_hits(), true, cx);
        }

        // Verify all 30 books finished (15,000 hits), cold workers dropped, cold pools bounded <= 4,
        // and O(D + visible) row/span/step helpers match the reference `all_rows` exactly.
        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let state = all.read(cx);
            assert!(!state.is_searching());
            assert_eq!(state.total_hits(), book_count * search::RESULT_LIMIT);
            for (idx, entry) in state.entries.iter().enumerate() {
                if idx >= warm_count {
                    assert!(entry.from_cold);
                    assert!(
                        entry.worker.is_none(),
                        "finished cold book {idx} must drop its search worker task"
                    );
                }
            }
            let live_cold_pools = shareds[warm_count..]
                .iter()
                .filter(|s| s.read(cx).search.has_worker())
                .count();
            assert!(
                live_cold_pools <= MAX_RETAINED_COLD_POOLS,
                "retained cold search pools ({live_cold_pools}) exceeded cap ({MAX_RETAINED_COLD_POOLS})"
            );

            let (ref_rows, ref_total) = all_rows(&state.entries);
            assert_eq!(total_height(&state.entries), ref_total);
            for scale in [1.0f32, 1.25] {
                let height = 700.0f32;
                let max_scroll = (ref_total * scale - height).max(0.0);
                for scrolled in [0.0f32, 12_345.0, max_scroll * 0.5, max_scroll] {
                    let from = ref_rows.partition_point(|(row, top)| {
                        (top + row.height()) * scale < scrolled - OVERSCAN
                    });
                    let to = ref_rows
                        .partition_point(|(_, top)| top * scale <= scrolled + height + OVERSCAN);
                    let (vis, total) =
                        visible_rows(&state.entries, scale, scrolled, height, OVERSCAN);
                    assert_eq!(total, ref_total);
                    assert_eq!(vis, ref_rows[from..to]);
                    assert!(
                        vis.len() < 30,
                        "visible_rows should stay bounded (got {} of {})",
                        vis.len(),
                        ref_rows.len()
                    );
                }
            }
            // Spot-check row_vertical_span and step_hit across document boundaries.
            let last_key = keys[book_count - 1];
            let last_hit = search::RESULT_LIMIT - 1;
            let (span_top, span_h, span_total) =
                row_vertical_span(&state.entries, last_key, Some(last_hit)).unwrap();
            let &(ref_last_row, ref_last_top) = ref_rows.last().unwrap();
            assert_eq!(
                ref_last_row,
                AllRow::Hit {
                    doc_idx: book_count - 1,
                    hit_idx: last_hit,
                }
            );
            assert_eq!(span_top, ref_last_top);
            assert_eq!(span_h, HIT_ROW);
            assert_eq!(span_total, ref_total);
            assert_eq!(
                step_hit(&state.entries, Some((last_key, last_hit)), true),
                Some((keys[0], 0))
            );
            assert_eq!(
                step_hit(&state.entries, Some((keys[0], 0)), false),
                Some((last_key, last_hit))
            );
        });

        // Evict the previously warm books after the results have arrived.
        win.update(cx, |_, _, cx| {
            for (_, view) in &tabs[..warm_count] {
                view.update(cx, |v, cx| {
                    if !v.is_cold() {
                        assert!(v.release_cold(cx));
                    }
                });
            }
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let live = shareds
                .iter()
                .filter(|doc| doc.read(cx).search.has_worker())
                .count();
            assert!(
                live <= MAX_RETAINED_COLD_POOLS,
                "{live} pools after eviction"
            );
            assert!(!shareds[0].read(cx).search.has_worker());
        });
    }

    #[gpui::test]
    fn all_documents_search_handles_tab_closed_or_changed_during_search(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (s1, s2, s3, _s4, req1, req2, req3, req4) = cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let options = test_session(cx);
            let (s1, seed1, req1) = make_pdf_seed(dir.path(), "doc-1.pdf", 3, cx);
            let (s2, seed2, req2) = make_pdf_seed(dir.path(), "doc-2.pdf", 3, cx);
            let (s3, seed3, req3) = make_pdf_seed(dir.path(), "doc-3.pdf", 3, cx);
            let (s4, seed4, req4) = make_pdf_seed(dir.path(), "doc-4.pdf", 3, cx);
            window::open(options, vec![seed1, seed2, seed3, seed4], None, cx);
            (s1, s2, s3, s4, req1, req2, req3, req4)
        });
        cx.run_until_parked();

        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let tabs: Vec<(String, Entity<Viewer>)> = cx.read(|cx| {
            win.read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .map(|(id, _, _, v)| (id.clone(), v.clone()))
                .collect()
        });
        let (tab_1_id, view_1) = tabs[0].clone();
        let (_tab_2_id, view_2) = tabs[1].clone();
        let (_tab_3_id, view_3) = tabs[2].clone();
        let (_tab_4_id, view_4) = tabs[3].clone();

        win.update(cx, |ws, window, cx| {
            ws.activate_tab(&tab_1_id, window, cx);
            view_1.update(cx, |v, cx| {
                v.focus_search(window, cx);
                v.set_search_scope(SearchScope::All, window, cx);
                v.run_search("query", cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        let key_1 = DocKey::Shared(s1.entity_id());
        let key_2 = DocKey::Shared(s2.entity_id());
        let key_3 = DocKey::Shared(s3.entity_id());
        let _stop_1 = req1().expect("doc-1 started");
        let stop_2 = req2();

        // 1. Closing a tab mid-search cancels its worker immediately, clears its search pool,
        //    removes it from AllSearch, and pumps the next queued tab into the freed slot.
        win.update(cx, |_, _, cx| {
            view_2.update(cx, |v, cx| v.release(cx));
        })
        .unwrap();
        cx.run_until_parked();

        if let Some(stop_2) = stop_2 {
            assert!(
                stop_2.load(Ordering::Relaxed),
                "closing a searching tab must cancel its worker immediately"
            );
            assert!(
                req3().is_some(),
                "freeing a concurrency slot must immediately start the next queued document"
            );
        }
        assert!(
            !cx.read(|cx| s2.read(cx).search.has_worker()),
            "closing the last view of a document must drop its search pool"
        );
        assert!(!cx.read(|cx| {
            AllSearch::try_entity(cx)
                .unwrap()
                .read(cx)
                .entries
                .iter()
                .any(|e| e.key == key_2)
        }));

        // 2. Closing a still-queued tab removes it before it ever launches.
        win.update(cx, |_, _, cx| {
            view_4.update(cx, |v, cx| v.release(cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(req4().is_none(), "closed queued tab must never be launched");
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).entries.len()),
            2
        );

        // Deliver hits for doc-1 (page 1) and doc-3 (page 3).
        deliver_results(key_1, vec![hit(1, 0, 0, "query")], false, cx);
        let _ = req3();
        deliver_results(key_3, vec![hit(3, 0, 0, "query")], false, cx);
        win.update(cx, |_, _, cx| {
            view_1.update(cx, |v, cx| v.select_all_hit(key_3, 0, false, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| AllSearch::try_entity(cx).unwrap().read(cx).current),
            Some((key_3, 0))
        );

        // 3. Reopening a warm document with a new revision and fewer pages clears stale hits,
        //    clears stale current selection, re-queues search under the new revision, and
        //    keeps out-of-bounds page jumps harmless.
        let rev_v2 = "rev-doc-3-v2".to_owned();
        let req3_v2 = cx.update(|cx| s3.update(cx, |doc, _| doc.search.observe_requests(&rev_v2)));
        let changed = win
            .update(cx, |_, _, cx| {
                view_3.update(cx, |v, cx| {
                    let doc = v.document.as_mut().unwrap();
                    doc.revision = std::sync::Arc::from(rev_v2.as_str());
                    doc.pages.truncate(1);
                    v.page = 1;
                    let changed = v.notify_all_search_document_ready(None, cx);
                    v.jump_to_all_match_here(3, cx);
                    changed
                })
            })
            .unwrap();
        cx.run_until_parked();
        assert!(changed);
        assert!(
            req3_v2().is_some(),
            "changed document must be re-searched under its new revision"
        );
        assert_eq!(
            cx.read(|cx| view_3.read(cx).page),
            1,
            "out-of-bounds jump on a shortened document must be ignored"
        );
        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let state = all.read(cx);
            assert_eq!(state.current, None);
            let e3 = state.entries.iter().find(|e| e.key == key_3).unwrap();
            assert!(e3.results.is_empty());
            assert_eq!(e3.revision, rev_v2);
            assert_eq!(e3.state, DocState::Searching);
        });

        // 4. Mutating a SharedDocument while its tab is cold invalidates cold search metadata
        //    so stale revision/bytes are never reused and stale hits are purged immediately.
        win.update(cx, |ws, window, cx| {
            ws.activate_tab(&tabs[2].0, window, cx);
            view_1.update(cx, |v, cx| assert!(v.release_cold(cx)));
            assert!(view_1.read(cx).cold_search_info().is_some());
        })
        .unwrap();
        s1.update(cx, |doc, cx| {
            doc.generation += 1;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.read(|cx| view_1.read(cx).cold_search_info().is_none()),
            "shared_changed on a cold tab must clear stale cold search_source and revision"
        );
        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let e1 = all
                .read(cx)
                .entries
                .iter()
                .find(|e| e.key == key_1)
                .unwrap();
            assert!(
                e1.results.is_empty(),
                "invalidated cold document must drop stale hits"
            );
            assert!(e1.invalidated);
        });
    }

    #[gpui::test]
    fn printed_opening_tab_joins_the_same_search_when_ready(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (first, _first_request, request) = cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let options = test_session(cx);
            let (first, a, first_request) = make_pdf_seed(dir.path(), "first.pdf", 1, cx);
            let (_, b, request) = make_pdf_seed(dir.path(), "opening.pdf", 1, cx);
            window::open(options, vec![a, b], None, cx);
            (first, first_request, request)
        });
        cx.run_until_parked();
        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let (viewer, doc) = win
            .update(cx, |ws, window, cx| {
                let first_tab = ws.agent_tabs().1[0].0.clone();
                ws.activate_tab(&first_tab, window, cx);
                let tabs = ws.agent_tabs().1;
                let viewer = tabs[1].3.clone();
                let doc = viewer.update(cx, |v, _| {
                    v.status = Status::Opening;
                    v.document.take().unwrap()
                });
                tabs[0].3.update(cx, |v, cx| {
                    v.focus_search(window, cx);
                    v.set_search_scope(SearchScope::All, window, cx);
                    v.run_search("word", cx);
                });
                (viewer, doc)
            })
            .unwrap();
        cx.run_until_parked();
        deliver_results(DocKey::Shared(first.entity_id()), vec![], false, cx);
        let generation = cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let state = all.read(cx);
            assert_eq!(state.entries.len(), 2);
            assert!(state.is_searching());
            state.generation
        });
        assert!(request().is_none());
        viewer.update(cx, |v, cx| {
            v.document = Some(doc);
            v.status = Status::Open;
            assert!(v.notify_all_search_document_ready(None, cx));
        });
        cx.run_until_parked();
        assert!(request().is_some());
        let key = cx.read(|cx| viewer.read(cx).doc_key(cx).unwrap());
        deliver_results(key, vec![hit(1, 0, 0, "word")], false, cx);
        cx.update(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            assert_eq!(all.read(cx).generation, generation);
            assert_eq!(all.read(cx).total_hits(), 1);
            // Cold completion releases the subscription. Waking must restore
            // native placement without rerunning the document search.
            all.update(cx, |state, _| {
                let entry = state.entries.iter_mut().find(|e| e.key == key).unwrap();
                entry.from_cold = true;
                entry.cancel_worker();
                entry.visuals = Default::default();
            });
            viewer.update(cx, |v, cx| {
                assert!(!v.notify_all_search_document_ready(None, cx))
            });
            assert!(request().is_none());
            let state = all.read(cx);
            let entry = state.entries.iter().find(|e| e.key == key).unwrap();
            let found = &entry.results[0];
            assert!(
                entry
                    .visuals
                    .range(" word", &state.query, &entry.results, found)
                    .is_none()
            );
            assert!(
                request().is_some(),
                "drift was sent to the native placement worker"
            );
        });
    }

    // Drive the real password/prepared handover and ready notification with
    // synthetic engine answers, so no encrypted fixture or provider is needed.
    #[gpui::test]
    fn prepared_open_hands_over_the_running_all_search(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let paths = [
            "password.pdf",
            "restrictions.pdf",
            "cancelled.pdf",
            "closed.pdf",
        ]
        .map(|name| dir.path().join(name));
        for path in &paths {
            std::fs::write(path, b"%PDF-1.4\n").unwrap();
        }
        let (first_owner, first_request) = cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let options = test_session(cx);
            let (first_owner, first, request) = make_pdf_seed(dir.path(), "first.pdf", 1, cx);
            let mut seeds = vec![first];
            seeds.extend((0..paths.len()).map(|_| Seed::blank()));
            window::open(options, seeds, None, cx);
            (first_owner, request)
        });
        cx.run_until_parked();
        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let viewers = win
            .update(cx, |ws, window, cx| {
                let first_id = ws.agent_tabs().1[0].0.clone();
                ws.activate_tab(&first_id, window, cx);
                let tabs = ws.agent_tabs().1;
                let viewers: Vec<_> = tabs[1..].iter().map(|tab| tab.3.clone()).collect();
                for (viewer, path) in viewers.iter().zip(&paths) {
                    viewer.update(cx, |v, cx| {
                        v.remember_viewer_id(cx);
                        v.options.file = Some(path.clone());
                        v.status = Status::Opening;
                    });
                }
                tabs[0].3.update(cx, |v, cx| {
                    v.focus_search(window, cx);
                    v.set_search_scope(SearchScope::All, window, cx);
                    v.run_search("word", cx);
                });
                viewers
            })
            .unwrap();
        cx.run_until_parked();
        assert!(first_request().is_some(), "the original search is running");
        let generation = cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let state = all.read(cx);
            assert_eq!(state.entries.len(), 5);
            for viewer in &viewers {
                let key = DocKey::Viewer(viewer.entity_id());
                assert_eq!(
                    state.entries.iter().find(|e| e.key == key).unwrap().state,
                    DocState::Opening
                );
            }
            state.generation
        });
        win.update(cx, |_, window, cx| {
            // The password check blocks the first, third and fourth opening.
            // Restrictions alone prepare without displaying a question.
            for i in [0, 2, 3] {
                viewers[i].update(cx, |v, cx| {
                    v.show_password_for_test(paths[i].clone(), false, window, cx);
                });
            }
            viewers[2].update(cx, |v, cx| v.dismiss(window, cx));
            viewers[3].update(cx, |v, cx| v.release(cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let state = all.read(cx);
            assert!(
                state
                    .entries
                    .iter()
                    .find(|e| e.key == DocKey::Viewer(viewers[2].entity_id()))
                    .is_none_or(|entry| matches!(entry.state, DocState::Failed(_)))
            );
            assert!(
                !state
                    .entries
                    .iter()
                    .any(|e| e.key == DocKey::Viewer(viewers[3].entity_id()))
            );
        });

        // Free the origin's queue slot even on a one-worker machine.
        deliver_results(DocKey::Shared(first_owner.entity_id()), vec![], false, cx);
        for i in [0, 1] {
            let (key, requests) = win
                .update(cx, |_, window, cx| {
                    viewers[i].update(cx, |v, cx| {
                        let old = DocKey::Viewer(viewers[i].entity_id());
                        let slow = crate::viewport::SLOW_FILES.with(|flag| flag.replace(true));
                        let edits = crate::pilot_edit::PilotEdit::new(paths[i].clone(), None);
                        v.unlock_for_test(paths[i].clone(), edits, window, cx);
                        crate::viewport::SLOW_FILES.with(|flag| flag.set(slow));
                        let owner = v.owner().unwrap().clone();
                        let key = DocKey::Shared(owner.entity_id());
                        let all = AllSearch::try_entity(cx).unwrap();
                        let state = all.read(cx);
                        assert_eq!(state.generation, generation);
                        assert!(!state.entries.iter().any(|entry| entry.key == old));
                        assert_eq!(
                            state
                                .entries
                                .iter()
                                .filter(|entry| entry.key == key)
                                .count(),
                            1
                        );
                        assert_eq!(
                            state
                                .entries
                                .iter()
                                .find(|entry| entry.key == key)
                                .unwrap()
                                .state,
                            DocState::Opening
                        );
                        let path = owner.read(cx).view_path();
                        let revision = crate::engine::file_revision(&path).unwrap();
                        let requests =
                            owner.update(cx, |owner, _| owner.search.observe_requests(&revision));
                        let opened = cx
                            .global::<session::Session>()
                            .readers
                            .inert_pdf_pages(path, vec![sample_page_box()]);
                        v.finish_opened(v.next_document, Ok(opened), None, cx);
                        (key, requests)
                    })
                })
                .unwrap();
            cx.run_until_parked();
            assert!(
                requests().is_some(),
                "prepared document must be searched after ready"
            );
            deliver_results(key, vec![hit(1, 0, 0, "word")], false, cx);
        }
        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            assert_eq!(all.read(cx).generation, generation);
            assert_eq!(all.read(cx).total_hits(), 2);
        });
    }

    #[gpui::test]
    fn all_documents_search_skips_locked_pdf_and_purges_closed_protected_pdf(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (plain_shared, locked_shared, secret_shared, req_plain, req_locked, req_secret) = cx
            .update(|cx| {
                crate::field::install(cx);
                crate::shell::commands::bind_keys(cx);
                let options = test_session(cx);
                let (plain_shared, seed_plain, req_plain) =
                    make_pdf_seed(dir.path(), "plain.pdf", 2, cx);
                let (locked_shared, seed_locked, req_locked) =
                    make_pdf_seed(dir.path(), "locked.pdf", 2, cx);
                let (secret_shared, seed_secret, req_secret) =
                    make_pdf_seed(dir.path(), "secret.pdf", 2, cx);
                secret_shared.update(cx, |doc, _| doc.protected = true);
                window::open(
                    options,
                    vec![seed_plain, seed_locked, seed_secret],
                    None,
                    cx,
                );
                (
                    plain_shared,
                    locked_shared,
                    secret_shared,
                    req_plain,
                    req_locked,
                    req_secret,
                )
            });
        cx.run_until_parked();

        let win = cx.read(|cx| session::workspaces(cx)[0]);
        let tabs: Vec<(String, Entity<Viewer>)> = cx.read(|cx| {
            win.read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .map(|(id, _, _, v)| (id.clone(), v.clone()))
                .collect()
        });
        let (tab_plain_id, view_plain) = tabs[0].clone();
        let (_tab_locked_id, view_locked) = tabs[1].clone();
        let (_tab_secret_id, view_secret) = tabs[2].clone();
        let locked_path = dir.path().join("locked.pdf");

        // Tab 2 shows a password dialog (even in `checking: true` state where `waiting_for_password`
        // is false) while Tab 3 is an unlocked protected PDF released cold.
        win.update(cx, |ws, window, cx| {
            ws.activate_tab(&tab_plain_id, window, cx);
            view_locked.update(cx, |v, cx| {
                v.show_password_for_test(locked_path.clone(), true, window, cx);
                assert!(v.has_password_dialog());
            });
            view_secret.update(cx, |v, cx| assert!(v.release_cold(cx)));
            view_plain.update(cx, |v, cx| {
                v.focus_search(window, cx);
                v.set_search_scope(SearchScope::All, window, cx);
                v.run_search("TOP-SECRET-TOKEN", cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        assert!(
            req_locked().is_none(),
            "password-locked tab must never launch a search worker"
        );

        let key_plain = DocKey::Shared(plain_shared.entity_id());
        let key_secret = DocKey::Shared(secret_shared.entity_id());
        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let keys: Vec<DocKey> = all.read(cx).entries.iter().map(|e| e.key).collect();
            assert_eq!(
                keys,
                vec![key_plain, DocKey::Shared(locked_shared.entity_id()), key_secret],
                "password-locked PDF must be reported while unlocked cold protected PDF stays searchable"
            );
            assert!(matches!(all.read(cx).entries[1].state, DocState::Failed(_)));
            assert!(all.read(cx).entries[2].protected);
            assert!(all.read(cx).entries[2].from_cold);
        });
        assert!(
            cx.read(|cx| view_secret.read(cx).document.is_none()),
            "searching an unlocked cold protected PDF must not wake its tile cache"
        );

        let _ = req_plain();
        deliver_results(key_plain, vec![], false, cx);
        let _ = req_secret();
        deliver_results(
            key_secret,
            vec![hit(2, 0, 0, "TOP-SECRET-TOKEN")],
            false,
            cx,
        );

        // Immediately upon completion, a cold protected PDF must clear its search pool
        // rather than retaining decrypted scratch in `retained_cold_pools`.
        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let state = all.read(cx);
            assert_eq!(state.total_hits(), 1);
            assert!(state.entries[2].worker.is_none());
            assert!(
                !secret_shared.read(cx).search.has_worker(),
                "cold protected PDF must clear its search scratch pool immediately on completion"
            );
            assert!(
                !state
                    .retained_cold_pools
                    .iter()
                    .any(|w| w.entity_id() == secret_shared.entity_id()),
                "protected PDF must never be retained in cold pool cache"
            );
        });

        // Closing the unlocked protected tab purges all its excerpts from AllSearch immediately.
        win.update(cx, |_, _, cx| {
            view_secret.update(cx, |v, cx| v.release(cx));
        })
        .unwrap();
        cx.run_until_parked();

        cx.read(|cx| {
            let all = AllSearch::try_entity(cx).unwrap();
            let state = all.read(cx);
            assert_eq!(state.entries.len(), 2);
            assert_eq!(state.entries[0].key, key_plain);
            assert_eq!(state.total_hits(), 0);
            assert_eq!(state.current, None);
            assert!(
                state.entries.iter().all(|e| e
                    .results
                    .iter()
                    .all(|h| !h.excerpt.matched.contains("TOP-SECRET-TOKEN"))),
                "closing a protected PDF must purge its excerpts from AllSearch immediately"
            );
        });
    }

    #[gpui::test]
    fn escape_in_all_open_search_closes_only_invoking_pane_and_keeps_query_recall(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (alpha, beta, _req_a, _req_b) = cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let options = test_session(cx);
            let (alpha, seed_a, req_a) = make_pdf_seed(dir.path(), "alpha.pdf", 3, cx);
            let (beta, seed_b, req_b) = make_pdf_seed(dir.path(), "beta.pdf", 4, cx);
            window::open(options.clone(), vec![seed_a], None, cx);
            window::open(options, vec![seed_b], None, cx);
            (alpha, beta, req_a, req_b)
        });
        cx.run_until_parked();

        let windows = cx.read(session::workspaces);
        assert_eq!(windows.len(), 2);
        let win1 = windows[0];
        let win2 = windows[1];
        let view_a = cx.read(|cx| win1.read(cx).unwrap().agent_tabs().1[0].3.clone());
        let view_b = cx.read(|cx| win2.read(cx).unwrap().agent_tabs().1[0].3.clone());

        win1.update(cx, |_, window, cx| {
            window.activate_window();
            view_a.update(cx, |v, cx| {
                v.focus_search(window, cx);
                v.set_search_scope(SearchScope::All, window, cx);
                v.sync_query_field_text("old", window, cx);
                v.submit_search(true, cx);
            });
        })
        .unwrap();
        win2.update(cx, |_, window, cx| {
            view_b.update(cx, |v, cx| {
                v.sync_all_search_panel("old", false, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        let key_a = DocKey::Shared(alpha.entity_id());
        let key_b = DocKey::Shared(beta.entity_id());
        deliver_results(key_a, vec![hit(1, 0, 0, "old")], false, cx);
        deliver_results(key_b, vec![hit(2, 0, 0, "old")], false, cx);

        win1.update(cx, |_, window, cx| {
            window.activate_window();
            view_a.update(cx, |v, cx| v.focus_search(window, cx));
        })
        .unwrap();
        cx.run_until_parked();

        cx.read(|cx| {
            assert!(!view_a.read(cx).search_is_running(cx));
            assert_eq!(view_a.read(cx).with_search_marks(cx, |m| m.len()), 1);
            assert_eq!(view_b.read(cx).with_search_marks(cx, |m| m.len()), 1);
        });

        cx.simulate_keystrokes(win1.window(), "escape");
        cx.run_until_parked();

        win1.update(cx, |_, window, cx| {
            let viewer_a = view_a.read(cx);
            assert!(
                !viewer_a.search_visible(),
                "Escape in All open Search must close the invoking pane's sidebar"
            );
            assert!(
                viewer_a.focus.is_focused(window),
                "Escape in All open Search must return keyboard focus to the invoking pane"
            );
            assert_eq!(
                viewer_a.with_search_marks(cx, |m| m.len()),
                0,
                "Escape in All open Search must clear highlights in the invoking pane"
            );
        })
        .unwrap();

        cx.read(|cx| {
            let viewer_b = view_b.read(cx);
            assert!(
                viewer_b.search_visible() && viewer_b.in_all_search(),
                "Escape in one pane must keep the other pane's All open search active"
            );
            assert_eq!(
                viewer_b.with_search_marks(cx, |m| m.len()),
                1,
                "Escape in one pane must keep the other pane's highlights"
            );
            let sidebar_b = viewer_b.tab.sidebar.as_ref().expect("other sidebar open");
            assert_eq!(sidebar_b.text, "old");
            assert_eq!(sidebar_b.query.as_ref().unwrap().read(cx).text(), "old");

            let all = AllSearch::try_entity(cx).unwrap();
            let state = all.read(cx);
            assert_eq!(state.raw_query, "old");
            assert_eq!(
                state
                    .entries
                    .iter()
                    .find(|e| e.key == key_b)
                    .expect("other pane entry kept")
                    .results[0]
                    .excerpt
                    .matched,
                "old"
            );
        });

        // Reopening Search with Cmd/Ctrl+F in the invoking pane recalls its previous query.
        win1.update(cx, |_, window, cx| {
            view_a.update(cx, |viewer, cx| viewer.focus_search(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let sidebar_a = view_a
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .expect("sidebar reopened");
            assert!(view_a.read(cx).search_visible());
            assert_eq!(
                sidebar_a.text, "old",
                "Escape in All open must keep sidebar.text for Cmd/Ctrl+F recall"
            );
            assert_eq!(
                sidebar_a.query.as_ref().unwrap().read(cx).text(),
                "old",
                "Escape in All open must keep the query field text for Cmd/Ctrl+F recall"
            );
        });
    }
}
