//! The document's page operations (M18, section 9.2). An operation belongs to the shared document:
//! it runs on a worker that holds the document's directory, as a Save does, and every view follows
//! its pages through the operation's page-identity delta when it reads the new bytes. While it runs,
//! editing, Save, OCR adoption and draft writes of the document wait (Electron's document operation
//! lease), so what it reads is what the history holds when it is recorded.
use super::{SharedDocument, session};
use crate::{
    engine::Error,
    history::pages::PageMap,
    layout::PageBox,
    pilot_edit::{PageOp, Paged, PagesDone},
};
use gpui::{Context, Task};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

/// How many page maps the document keeps for views that read its bytes later.
const KEPT_MOVES: usize = 32;

/// The page maps from a generation to the current one are no longer all kept: where its pages went is
/// unknown.
#[derive(Debug, PartialEq)]
pub struct Forgotten;

impl SharedDocument {
    /// Keeps the page map of the change that made the current generation, if it moved pages.
    pub(super) fn moved(&mut self, map: Option<Arc<PageMap>>, checkpoint: Option<u64>) {
        self.review.moved(map.as_deref(), checkpoint);
        if let Some(map) = map {
            self.scan.moved(&map, checkpoint);
            self.moves.push((self.generation, map));
            if self.moves.len() > KEPT_MOVES {
                self.forgotten = self.moves.remove(0).0;
            }
        }
    }

    /// The page map from the bytes of generation `from` to the current ones, or `None` when no change
    /// in between moved a page. A change without a map (a Save, OCR) keeps every page where it is. A
    /// change whose map is no longer kept makes the answer unknown, never a partial map.
    pub fn moves_since(&self, from: u64) -> Result<Option<PageMap>, Forgotten> {
        if from < self.forgotten {
            return Err(Forgotten);
        }
        Ok(self
            .moves
            .iter()
            .filter(|(generation, _)| *generation > from && *generation <= self.generation)
            .fold(None, |composed: Option<PageMap>, (_, map)| {
                Some(match composed {
                    None => (**map).clone(),
                    Some(composed) => composed.then(map),
                })
            }))
    }

    /// Another view's page operation, or its Undo or Redo, committed bytes whose pages `map` gives, as
    /// `finish_pages` and `set_edits` record one.
    #[cfg(test)]
    pub fn commit_moved(&mut self, map: PageMap, cx: &mut Context<Self>) {
        self.advance_generation();
        self.moved(Some(Arc::new(map)), None);
        cx.notify();
    }

    #[cfg(test)]
    pub fn commit_pages_for_test(
        &mut self,
        map: PageMap,
        parsed: Vec<crate::history::annotations::Entity>,
        cx: &mut Context<Self>,
    ) {
        if let Some(edits) = &mut self.edits {
            edits.apply_pages_for_test(map.clone(), parsed);
        }
        self.advance_generation();
        self.moved(Some(Arc::new(map)), None);
        cx.notify();
    }

    /// Why a page operation cannot start now, as an `errors` key, or `None`.
    pub fn pages_blocked(&self) -> Option<&'static str> {
        if self.edits.as_ref().is_none_or(|edits| !edits.ready()) {
            return Some("errors.pageOps.prepare");
        }
        if self.saving || self.paging || self.correcting || self.ocr.applying() {
            return Some("pageOps.operationInProgress");
        }
        None
    }

    /// Refuses pages a view chose on the bytes of another generation than the current one (T3): a view
    /// that has not read another view's change yet, or a command list or dialog opened before a change,
    /// names pages by where they were, and those places may now hold other pages (Electron's
    /// `isSelectionRevisionPending`). The refusal names its catalog key.
    pub fn current(&self, generation: u64) -> Result<(), Error> {
        if generation == self.generation {
            Ok(())
        } else {
            Err(Error::new("stale", "errors.pageOps.changed"))
        }
    }

    /// Starts `op` on the bytes the views show, whose pages are `pages`, chosen on the bytes of
    /// `generation`. The task answers once the history holds the result, or why nothing changed.
    pub fn run_pages(
        &mut self,
        op: PageOp,
        pages: Arc<[PageBox]>,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<Paged, Error>>, Error> {
        let never = Arc::new(AtomicBool::new(false));
        self.run_pages_cancellable(op, pages, generation, never, |_, _| {}, cx)
    }

    /// Starts `op` with live progress notifications and cooperative cancellation.
    pub fn run_pages_cancellable(
        &mut self,
        op: PageOp,
        pages: Arc<[PageBox]>,
        generation: u64,
        cancelled: Arc<AtomicBool>,
        on_progress: impl FnMut(u32, u32) + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<Paged, Error>>, Error> {
        self.current(generation)?;
        if let Some(key) = self.pages_blocked() {
            return Err(Error::new("busy", key));
        }
        // An open note is not in the history yet; its page could move or go away under it.
        if self.has_open_note() {
            return Err(Error::new(
                "note",
                "Finish or cancel the note being written first.",
            ));
        }
        let name = op.name();
        let revision = self.revision.clone();
        let edits = self.edits.as_mut().expect("checked above");
        let ticket = edits.begin_pages(op, &revision, pages)?;
        edits.set_paging(true);
        self.paging = true;
        session::log(
            json!({"event": "page-operation-started", "operation": name}),
            cx,
        );
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { ticket.run_cancellable(&cancelled, on_progress) });
        Ok(cx.spawn(async move |this, cx| {
            let done = task.await;
            this.update(cx, |document, cx| document.finish_pages(name, done, cx))
                .unwrap_or_else(|_| Err(Error::new("closed", "The document closed")))
        }))
    }

    fn finish_pages(
        &mut self,
        name: &'static str,
        done: PagesDone,
        cx: &mut Context<Self>,
    ) -> Result<Paged, Error> {
        self.paging = false;
        let edits = self.edits.as_mut().expect("a page operation ran on edits");
        edits.set_paging(false);
        let result = edits.finish_pages(done);
        // The operation may have created the document's directory, even when it then failed.
        self.directory = edits.directory_id();
        self.destination = edits.source();
        self.requires_save_as = edits.needs_save_as();
        if matches!(
            result,
            Ok(Paged::Done { .. } | Paged::Equalized { changed: true, .. })
        ) {
            self.working = edits.working().map(Arc::new);
            let moved = edits.moved();
            let checkpoint = edits.moved_checkpoint();
            self.advance_generation();
            self.moved(moved, checkpoint);
        }
        session::log(
            json!({"event": "page-operation", "operation": name,
            "outcome": match &result {
                Ok(Paged::Done { .. } | Paged::Equalized { changed: true, .. }) => "done".to_owned(),
                Ok(Paged::Unchanged | Paged::Equalized { changed: false, .. }) => "unchanged".to_owned(),
                Err(error) => error.code.clone(),
            }}),
            cx,
        );
        self.drafts.stored = None;
        self.persist_drafts(cx);
        cx.notify();
        result
    }

    /// Writes `pages` of the bytes the views show, chosen on the bytes of `generation`, with the unsaved
    /// edits, into a new PDF at `destination`. The document is not changed. The task answers with the
    /// file written.
    pub fn extract(
        &self,
        pages: Vec<u32>,
        generation: u64,
        destination: PathBuf,
        source: crate::output::Source,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<PathBuf, Error>>, Error> {
        self.current(generation)?;
        if let Some(key) = self.pages_blocked() {
            return Err(Error::new("busy", key));
        }
        let strings = cx
            .global::<crate::shell::settings::Settings>()
            .active
            .strings
            .clone();
        let task = cx
            .background_executor()
            .spawn(async move { source.extract(pages, destination, &strings) });
        Ok(cx.spawn(async move |this, cx| {
            let written = task.await;
            let _ = this.update(cx, |_, cx| {
                session::log(
                    json!({"event": "pages-extracted", "ok": written.is_ok()}),
                    cx,
                );
            });
            written
        }))
    }
}
