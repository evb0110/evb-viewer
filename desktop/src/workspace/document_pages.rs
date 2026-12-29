//! The document's page operations (M18, section 9.2). An operation belongs to the shared document:
//! it runs on a worker that holds the document's directory, as a Save does, and every view follows
//! its pages through the operation's page-identity delta when it reads the new bytes. While it runs,
//! editing, Save, OCR adoption and draft writes of the document wait (Electron's document operation
//! lease), so what it reads is what the history holds when it is recorded. An Undo or Redo of a page
//! operation or an OCR result runs the same way.
use super::{SharedDocument, session};
use crate::{
    engine::Error,
    history::pages::PageMap,
    jobs::{Stop, files},
    layout::PageBox,
    output::pdf_copy::{PdfCopy, Written},
    pilot_edit::{Commit, Committed, PageOp, PageProgress, Paged, PagesDone, StepDone, StepTicket},
    scan::review::Carried,
    workspace::close::{Job, JobKind},
};
use futures::future::{Either, select};
use gpui::{Context, Task};
use serde_json::json;
use std::{sync::Arc, time::Duration};

/// How many page maps the document keeps for views that read its bytes later.
const KEPT_MOVES: usize = 32;

/// The longest that pages may take to be written into a file of their own.
const EXTRACTION_LIMIT: Duration = Duration::from_secs(30 * 60);
/// How long a stopped extraction may take to say whether it had written its file.
const EXTRACTION_ANSWER: Duration = Duration::from_secs(30);

/// The longest that anybody waits for the worker of an extraction.
pub(crate) const EXTRACTION_WAIT: Duration = EXTRACTION_LIMIT.saturating_add(EXTRACTION_ANSWER);

/// What became of an extraction. The limit stops it, but only the worker knows whether its file was written
/// by then.
async fn extracted(
    task: impl Future<Output = Result<Written, Error>> + Unpin,
    stop: &Stop,
    executor: &gpui::BackgroundExecutor,
) -> Result<Written, Error> {
    let task = match select(task, executor.timer(EXTRACTION_LIMIT)).await {
        Either::Left((written, _)) => return written,
        Either::Right((_, task)) => task,
    };
    stop.stop();
    match select(task, executor.timer(EXTRACTION_ANSWER)).await {
        Either::Left((Err(error), _)) if error.code == "cancelled" => {
            Err(Error::new("extract", "The extraction took too long"))
        }
        Either::Left((written, _)) => written,
        // A read or a write that hangs may never answer the stop.
        Either::Right(_) => Err(Error::new(
            "extract",
            "The extraction took too long. It is not known whether the file was written.",
        )
        .with_reason(crate::engine::UserReason::PublicationUncertain)),
    }
}

/// The page maps from a generation to the current one are no longer all kept: where its pages went is
/// unknown.
#[derive(Debug, PartialEq)]
pub struct Forgotten;

/// A page change the file does not hold yet, and the pages it took out of the document.
#[derive(Debug)]
pub(super) struct Unsaved {
    /// Its history entry. The next change of the same entry takes this one back.
    checkpoint: Option<u64>,
    generation: u64,
    removed: u32,
    by_agent: bool,
}

impl SharedDocument {
    /// Keeps the page map of the change that made the current generation, if it moved pages.
    pub(super) fn moved(&mut self, map: Option<Arc<PageMap>>, checkpoint: Option<u64>) {
        self.review.moved(map.as_deref(), checkpoint);
        if let Some(map) = map {
            // An emptied label does not stop a page operation, and its page may be gone now. Its view
            // sends it again once it knows where the pages went.
            self.notes.retain(|_, note| note.has_local_changes());
            let carried = self.scan.moved(&map, checkpoint);
            let taken_back = self
                .unsaved_pages
                .iter()
                .position(|change| checkpoint.is_some() && change.checkpoint == checkpoint);
            if let Some(index) = taken_back {
                self.unsaved_pages.remove(index);
            } else {
                self.unsaved_pages.push(Unsaved {
                    checkpoint,
                    generation: self.generation,
                    removed: map.removed_count(),
                    by_agent: false,
                });
            }
            self.moves.push((self.generation, map, carried, checkpoint));
            // A running recognition still has to learn where every page went.
            while self.moves.len() > KEPT_MOVES && !self.ocr.active() {
                self.forgotten = self.moves.remove(0).0;
            }
        }
    }

    fn mark_agent_change(&mut self, generation: u64) -> bool {
        if let Some(last) = self.unsaved_pages.last_mut()
            && last.generation > generation
        {
            last.by_agent = true;
            return true;
        }
        false
    }

    pub(super) fn agent_removed_count(&self) -> u32 {
        self.unsaved_pages
            .iter()
            .filter(|change| change.by_agent)
            .map(|change| change.removed)
            .sum()
    }

    fn agent_removed_after_step(&self, ticket: &StepTicket, by_agent: bool) -> Option<u32> {
        let (checkpoint, removed) = ticket.page_removals()?;
        let current = self.agent_removed_count();
        if let Some(taken_back) = self
            .unsaved_pages
            .iter()
            .find(|change| change.checkpoint == Some(checkpoint))
        {
            return (taken_back.by_agent && taken_back.removed > 0)
                .then(|| current.saturating_sub(taken_back.removed));
        }
        (by_agent && removed > 0).then(|| current.saturating_add(removed))
    }

    /// The Assistant made the change that followed `generation`, if one did.
    pub fn changed_by_agent(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.mark_agent_change(generation) {
            // The drafts record holds it for the next start. The change's own write may run already.
            self.persist_drafts(cx);
        }
    }

    /// The change an earlier start of the app left unsaved, without the history that could take it back.
    pub(super) fn recovered_removals(edits: Option<&crate::pilot_edit::PilotEdit>) -> Vec<Unsaved> {
        let removed = edits.map_or(0, |edits| edits.removed_by_assistant());
        (removed > 0)
            .then_some(Unsaved {
                checkpoint: None,
                generation: 0,
                removed,
                by_agent: true,
            })
            .into_iter()
            .collect()
    }

    /// The receipt of the Assistant's running file step, created before the worker starts.
    pub fn agent_step(&self) -> Option<Commit> {
        self.agent_step.clone()
    }

    /// The Assistant's changes that took pages out since the last Save: the generation each made, and
    /// how many pages went.
    pub fn agent_removals(&self) -> Vec<(u64, u32)> {
        self.unsaved_pages
            .iter()
            .filter(|change| change.by_agent && change.removed > 0)
            .map(|change| (change.generation, change.removed))
            .collect()
    }

    /// The page map from the bytes of generation `from` to the current ones, or `None` when no change
    /// in between moved a page. A change without a map (a Save, OCR) keeps every page where it is. A
    /// change whose map is no longer kept makes the answer unknown, never a partial map.
    pub fn moves_since(&self, from: u64) -> Result<Option<PageMap>, Forgotten> {
        Ok(self
            .changes_since(from)?
            .fold(None, |composed: Option<PageMap>, (map, _)| {
                Some(match composed {
                    None => map.clone(),
                    Some(composed) => composed.then(map),
                })
            }))
    }

    /// As `moves_since`, but a change that was undone took no page away: its pages are the same ones.
    pub(super) fn kept_since(&self, from: u64) -> Result<PageMap, Forgotten> {
        if from < self.forgotten {
            return Err(Forgotten);
        }
        let changes = self.moves.iter().filter(|(made, ..)| *made > from);
        let count = changes.clone().next();
        let count = count.map_or(self.total_pages as u32, |(_, map, ..)| map.previous_count());
        let mut kept: Vec<(&PageMap, Option<u64>)> = Vec::new();
        for (_, map, _, step) in changes {
            // The next change of the same history entry takes it back.
            if step.is_some() && kept.last().is_some_and(|(_, last)| last == step) {
                kept.pop();
            } else {
                kept.push((&**map, *step));
            }
        }
        Ok(kept
            .into_iter()
            .fold(PageMap::identity(count), |all, (map, _)| all.then(map)))
    }

    /// The changes that `moves_since` composes, in order.
    pub(super) fn changes_since(
        &self,
        from: u64,
    ) -> Result<impl Iterator<Item = (&PageMap, &Carried)>, Forgotten> {
        if from < self.forgotten {
            return Err(Forgotten);
        }
        Ok(self
            .moves
            .iter()
            .filter(move |(made, ..)| *made > from && *made <= self.generation)
            .map(|(_, map, carried, _)| (&**map, carried)))
    }

    /// Another view's page operation, or its Undo or Redo, committed bytes whose pages `map` gives, as
    /// `finish_pages` and `set_edits` record one.
    #[cfg(test)]
    pub fn commit_moved(&mut self, map: PageMap, cx: &mut Context<Self>) {
        self.commit_step(map, None, cx);
    }

    /// `commit_moved` of an operation with this file checkpoint, or its Undo.
    #[cfg(test)]
    pub fn commit_step(&mut self, map: PageMap, checkpoint: Option<u64>, cx: &mut Context<Self>) {
        self.advance_generation(Some(&map));
        self.moved(Some(Arc::new(map)), checkpoint);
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
        self.advance_generation(Some(&map));
        self.moved(Some(Arc::new(map)), None);
        cx.notify();
    }

    /// Why a page operation cannot start now, as an `errors` key, or `None`.
    pub fn pages_blocked(&self) -> Option<&'static str> {
        if self.edits.as_ref().is_none_or(|edits| !edits.ready()) {
            return Some(if self.annotations_unreadable() {
                "annotations.inventoryIncompleteDocumentParseFailure"
            } else {
                "errors.pageOps.prepare"
            });
        }
        if self.changing_bytes() {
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
        by_agent: bool,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<Paged, Error>>, Error> {
        self.run_pages_cancellable(
            op,
            pages,
            generation,
            by_agent,
            (Stop::default(), |_| {}),
            cx,
        )
    }

    /// Starts `op` with live progress notifications and cooperative cancellation.
    pub fn run_pages_cancellable(
        &mut self,
        op: PageOp,
        pages: Arc<[PageBox]>,
        generation: u64,
        by_agent: bool,
        (stop, on_progress): (Stop, impl FnMut(PageProgress) + Send + 'static),
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<Paged, Error>>, Error> {
        if crate::application::update::sealed(cx) {
            return Err(Error::new("busy", "updates.restartingStatus"));
        }
        self.current(generation)?;
        if let Some(key) = self.pages_blocked() {
            return Err(Error::new("busy", key));
        }
        self.check_open_edits()?;
        let name = op.name();
        let local = !self.published_destination && !matches!(op, PageOp::Insert { .. });
        let revision = self.revision.clone();
        let prior_agent_removals = by_agent.then(|| self.agent_removed_count());
        let edits = self.edits.as_mut().expect("checked above");
        let mut ticket = edits.begin_pages(op, &revision, pages)?;
        ticket.review = self.review.snapshot();
        if let Some(prior) = prior_agent_removals {
            ticket = ticket.by_agent(prior);
        }
        edits.set_paging(true);
        session::log(
            json!({"event": "page-operation-started", "operation": name}),
            cx,
        );
        cx.notify();
        let (cancel, task) =
            files::run(self.work_lane(local), cx.background_executor(), move || {
                ticket.run_cancellable(&stop, on_progress)
            })
            .cancellable();
        self.paging_work = Some(cancel);
        Ok(cx.spawn(async move |this, cx| {
            let Some(done) = task.await else {
                return Err(Error::new("cancelled", "Cancelled"));
            };
            this.update(cx, |document, cx| {
                document.finish_pages(name, by_agent, done, cx)
            })
            .unwrap_or_else(|_| Err(Error::new("closed", "The document closed")))
        }))
    }

    fn finish_pages(
        &mut self,
        name: &'static str,
        by_agent: bool,
        done: PagesDone,
        cx: &mut Context<Self>,
    ) -> Result<Paged, Error> {
        self.paging_work = None;
        let edits = self.edits.as_mut().expect("a page operation ran on edits");
        edits.set_paging(false);
        let result = edits.finish_pages(done);
        // The operation may have created the document's directory, even when it then failed.
        let projection = edits.projection();
        let changed = matches!(
            result,
            Ok(Paged::Done { .. } | Paged::Equalized { changed: true, .. })
        );
        let movement = changed.then(|| (edits.moved(), edits.moved_checkpoint()));
        let before = self.generation;
        let switched_working = self.adopt_projection(projection);
        if let Some((moved, checkpoint)) = movement {
            self.advance_generation(moved.as_deref());
            self.moved(moved, checkpoint);
        } else if switched_working {
            self.advance_generation(None);
        }
        if by_agent {
            self.mark_agent_change(before);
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

    fn check_open_edits(&self) -> Result<(), Error> {
        // An open note is not in the history yet; its page could move or go away under it.
        if self.has_open_note() || self.unfinished_note().is_some() {
            return Err(
                Error::new("note", "Finish or cancel the note being written first.")
                    .with_reason(crate::engine::UserReason::FinishNote),
            );
        }
        if self.has_open_picture() {
            return Err(Error::new(
                "picture",
                "Finish or cancel the picture being placed first.",
            )
            .with_reason(crate::engine::UserReason::FinishPicture));
        }
        Ok(())
    }

    /// Runs an Undo or Redo that changes the current bytes, begun on the edits a view shows. The task
    /// answers once the history holds the other side, or why nothing changed.
    pub fn run_step(
        &mut self,
        mut ticket: StepTicket,
        agent: Option<Commit>,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<(), Error>>, Error> {
        if crate::application::update::sealed(cx) {
            return Err(Error::new("busy", "updates.restartingStatus"));
        }
        self.check_open_edits()?;
        let held = self.changing_bytes();
        let removed = self.agent_removed_after_step(&ticket, agent.is_some());
        let Some(edits) = self
            .edits
            .as_mut()
            .filter(|edits| !held && ticket.belongs_to(edits))
        else {
            return Err(StepTicket::busy());
        };
        if let Some(removed) = removed {
            ticket = ticket.with_removed_by_assistant(removed);
        }
        self.agent_step = agent;
        edits.set_paging(true);
        cx.notify();
        ticket.set_review(self.review.snapshot());
        let place = self.work_lane(!self.published_destination);
        let (cancel, task) =
            files::run(place, cx.background_executor(), move || ticket.run()).cancellable();
        self.paging_work = Some(cancel);
        Ok(cx.spawn(async move |this, cx| {
            let Some(done) = task.await else {
                return Err(Error::new("cancelled", "Cancelled"));
            };
            this.update(cx, |document, cx| document.finish_step(done, cx))
                .unwrap_or_else(|_| Err(Error::new("closed", "The document closed")))
        }))
    }

    pub fn paging_queued(&self) -> bool {
        self.paging_work.is_some_and(|c| c.is_queued())
    }

    pub fn cancel_paging(&mut self, cx: &mut Context<Self>) -> bool {
        let cancelled = self.paging_work.is_some_and(|c| c.cancel());
        if cancelled {
            self.paging_work = None;
            self.agent_step = None;
            if let Some(edits) = self.edits.as_mut() {
                edits.set_paging(false);
            }
            cx.notify();
        }
        cancelled
    }

    fn finish_step(&mut self, done: StepDone, cx: &mut Context<Self>) -> Result<(), Error> {
        self.paging_work = None;
        let edits = self.edits.as_mut().expect("a step ran on edits");
        edits.set_paging(false);
        let agent = self.agent_step.take();
        let (generation, before) = (self.generation, edits.content());
        let result = edits.finish_step(done);
        let after = edits.content();
        if result.is_ok() {
            let projection = edits.projection();
            let movement =
                (!edits.same_page_order()).then(|| (edits.moved(), edits.moved_checkpoint()));
            self.adopt_projection(projection);
            let map = movement.as_ref().and_then(|(moved, _)| moved.as_deref());
            self.advance_generation(map);
            if let Some((moved, checkpoint)) = movement {
                self.moved(moved, checkpoint);
            }
            if let Some(commit) = agent {
                self.mark_agent_change(generation);
                let _ = commit.set(Committed { before, after });
            }
        }
        self.drafts.stored = None;
        self.persist_drafts(cx);
        cx.notify();
        result
    }

    /// Writes `pages` of the bytes the views show, chosen on the bytes of `generation`, with the unsaved
    /// edits, into the approved `copy`. The document is not changed. The task answers with the
    /// file written.
    pub fn extract(
        &self,
        pages: Vec<u32>,
        generation: u64,
        options: crate::output::ExtractOptions,
        copy: PdfCopy,
        source: crate::output::Source,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<Written, Error>>, Error> {
        self.current(generation)?;
        if let Some(key) = self.pages_blocked() {
            return Err(Error::new("busy", key));
        }
        let name = source
            .destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let strings = cx
            .global::<crate::shell::settings::Settings>()
            .active
            .strings
            .clone();
        let stop = Stop::default();
        let running = stop.clone();
        let task = files::run(
            source.destination.clone(),
            cx.background_executor(),
            move || source.extract(pages, options, copy, &strings, &running),
        );
        let job = Job {
            document: self.key,
            kind: JobKind::Export,
            run: stop.run(),
        };
        session::extraction_started(job, name, stop.clone(), cx);
        Ok(cx.spawn(async move |this, cx| {
            let written = extracted(task, &stop, cx.background_executor()).await;
            cx.update(|cx| session::extraction_ended(job, cx));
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

#[cfg(test)]
mod draft_receipts {
    use super::*;
    use crate::{
        pilot_edit::{DocumentProjection, NoteDraft, NoteDrafts, PilotEdit},
        store::Store,
        workspace::document::SaveIntent,
    };
    use gpui::{AppContext, Entity, TestAppContext};
    use std::{path::Path, sync::Weak};

    const PAGE: PageBox = PageBox {
        view_box: [0., 0., 595., 842.],
        rotation: 0,
        user_unit: 1.,
    };

    struct Receipt {
        permit: Weak<()>,
        wanted: super::super::Drafting,
        result: Result<Option<String>, Error>,
        projection: Option<DocumentProjection>,
    }

    struct QueuedDraft {
        edits: PilotEdit,
        revision: String,
        wanted: super::super::Drafting,
        permit: Weak<()>,
    }

    fn queue_draft(shared: &Entity<SharedDocument>, cx: &mut TestAppContext) -> QueuedDraft {
        cx.update(|cx| {
            shared.update(cx, |doc, _| {
                let edits = doc.edits.clone().unwrap();
                assert!(!doc.drafts.writing);
                doc.drafts.writing = true;
                QueuedDraft {
                    wanted: doc.drafting(&edits),
                    edits,
                    revision: doc.revision.clone(),
                    permit: Arc::downgrade(&doc.drafts.permit),
                }
            })
        })
    }

    impl QueuedDraft {
        fn run(self) -> Receipt {
            let receipt = self.run_attempt();
            assert!(receipt.result.is_ok());
            receipt
        }

        fn run_attempt(self) -> Receipt {
            let Self {
                edits,
                revision,
                wanted,
                permit,
            } = self;
            // The actual draft writer runs to completion; only its app-thread reply is held.
            let (result, projection) =
                edits.store_drafts_with_projection(&revision, &wanted.notes, &permit);
            Receipt {
                permit,
                wanted,
                result,
                projection,
            }
        }
    }

    fn write_receipt(shared: &Entity<SharedDocument>, cx: &mut TestAppContext) -> Receipt {
        queue_draft(shared, cx).run()
    }

    fn deliver(shared: &Entity<SharedDocument>, receipt: Receipt, cx: &mut TestAppContext) {
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.settle_draft_receipt(
                    receipt.permit,
                    receipt.wanted,
                    false,
                    receipt.result,
                    receipt.projection,
                    cx,
                );
            })
        });
    }

    fn open_generated(root: &Path, cx: &mut TestAppContext) -> Entity<SharedDocument> {
        let bytes = crate::whiteboard::build_blank_pdf(2);
        let input = root.join("generated.pdf");
        std::fs::write(&input, &bytes).unwrap();
        let name = root.join("Combined.pdf");
        let revision = crate::engine::file_revision(&input).unwrap();
        let store = Store::open(&root.join("store")).unwrap();
        let mut edits = PilotEdit::generated_in(&store, name.clone(), &input).unwrap();
        edits.import(vec![], &revision).unwrap();
        cx.update(|cx| {
            session::tests::test_session(cx);
            cx.new(|cx| SharedDocument::new(name, revision, Some(edits), cx))
        })
    }

    fn delete_second_page(shared: &Entity<SharedDocument>, cx: &mut TestAppContext) -> PagesDone {
        let ticket = cx.update(|cx| {
            shared.update(cx, |doc, _| {
                let edits = doc.edits.as_mut().unwrap();
                let ticket = edits
                    .begin_pages(
                        PageOp::Delete { pages: vec![1] },
                        &doc.revision,
                        Arc::from([PAGE; 2]),
                    )
                    .unwrap();
                edits.set_paging(true);
                ticket
            })
        });
        // Run the actual engine and commit the private file; the caller chooses when
        // the UI receives its normal page-operation settlement.
        ticket.run()
    }

    fn finish_delete(shared: &Entity<SharedDocument>, done: PagesDone, cx: &mut TestAppContext) {
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                assert!(matches!(
                    doc.finish_pages("delete", false, done, cx).unwrap(),
                    Paged::Done { .. }
                ));
            })
        });
    }

    /// While a Save runs, its worker has the notes that are open in every view, as they are at that moment.
    #[gpui::test]
    fn a_save_knows_the_open_notes_of_every_view(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let note = |text: &str| {
            let mut note = NoteDraft::sticky(1, PAGE, [80., 700.], "#ffd400").unwrap();
            note.text = text.into();
            note
        };
        let during = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.persist = true;
                doc.set_note("a", Some(note("before the Save")), cx);
                let target = root.path().join("copy.pdf");
                let intent = SaveIntent::SaveAs {
                    path: target,
                    fact: None,
                };
                let revision = doc.revision.clone();
                let ticket = doc.begin_save(intent, &revision, Arc::from([PAGE; 2]), cx);
                ticket.unwrap().unwrap().during()
            })
        });
        let texts = |during: &crate::pilot_edit::DuringSave| {
            let notes = during.notes_for_test();
            let texts = notes
                .iter()
                .map(|(tab, note)| (tab.clone(), note.text.clone()));
            texts.collect::<Vec<_>>()
        };
        let a = ("a".to_owned(), "before the Save".to_owned());
        assert_eq!(texts(&during), std::slice::from_ref(&a));
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.set_note("b", Some(note("while it runs")), cx)
            })
        });
        assert_eq!(texts(&during), [a, ("b".into(), "while it runs".into())]);
    }

    /// An emptied label is kept for its style and stops no page operation. A record that names its
    /// deleted page could not be opened after a crash, and all other work in it would be lost too.
    #[gpui::test]
    fn a_page_move_drops_the_emptied_label_whose_page_may_be_gone(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let rect =
            crate::pilot_edit::geometry::Rect::from_pdf(PAGE, [30., 100., 130., 130.]).unwrap();
        let mut label = NoteDraft::label(1, rect, 12., 0);
        label.restyle_label("fontSize", json!(20.));
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.set_note("other", Some(label), cx);
                assert!(doc.note("other").is_some() && !doc.has_open_note());
                doc.commit_moved(PageMap::delete(2, &[1]).unwrap(), cx);
                assert!(doc.notes.is_empty());
            });
        });
    }

    #[cfg(unix)]
    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn delayed_first_draft_cannot_revive_the_revision_before_real_page_deletion(
        cx: &mut TestAppContext,
    ) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("Book.pdf");
        let bytes = crate::whiteboard::build_blank_pdf(2);
        std::fs::write(&path, &bytes).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store));
        edits.import(vec![], &revision).unwrap();
        let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        note.text = "The first page's note".into();
        edits.accept_sticky(note).unwrap();
        let shared = cx.update(|cx| {
            session::tests::test_session(cx);
            cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx))
        });
        std::fs::rename(&path, root.path().join("Moved.pdf")).unwrap();
        let receipt = write_receipt(&shared, cx);
        let prior = receipt
            .projection
            .as_ref()
            .unwrap()
            .working
            .as_ref()
            .unwrap()
            .path
            .clone();
        assert_eq!(std::fs::read(&prior).unwrap(), bytes);
        let generation = cx.read(|cx| shared.read(cx).generation);
        let (flush, waited) = futures::channel::oneshot::channel();
        cx.update(|cx| shared.update(cx, |doc, _| doc.drafts.flushes.push(flush)));

        let deleted = delete_second_page(&shared, cx);
        finish_delete(&shared, deleted, cx);
        let settled = cx.read(|cx| {
            let doc = shared.read(cx);
            assert_eq!(doc.generation, generation + 1);
            assert!(doc.requires_save_as && doc.published_path().is_none());
            doc.view_path()
        });
        assert_ne!(settled, prior);
        assert_eq!(
            crate::engine::read_page_sizes(&settled).unwrap().page_count,
            1
        );
        assert!(
            futures::executor::block_on(waited).unwrap(),
            "the flush waiter survives the generation change"
        );
        deliver(&shared, receipt, cx);
        assert_eq!(cx.read(|cx| shared.read(cx).view_path()), settled);
        assert_eq!(cx.read(|cx| shared.read(cx).generation), generation + 1);
        assert_eq!(
            crate::engine::read_page_sizes(&settled).unwrap().page_count,
            1
        );
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn existing_directory_draft_after_real_page_commit_does_not_publish_it_early(
        cx: &mut TestAppContext,
    ) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let generation = cx.read(|cx| shared.read(cx).generation);
        let r1 = cx.read(|cx| shared.read(cx).view_path());
        let queued = queue_draft(&shared, cx);
        let done = delete_second_page(&shared, cx);
        // The real store already committed r2; its owner still displays r1.
        let committed = cx.read(|cx| {
            shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .working()
                .unwrap()
                .path
                .clone()
        });
        assert_ne!(committed, r1);
        assert_eq!(
            crate::engine::read_page_sizes(&committed)
                .unwrap()
                .page_count,
            1
        );
        // The draft of r1 cannot replace what r2 committed.
        let receipt = queued.run_attempt();
        assert_eq!(
            receipt.result.as_ref().unwrap_err().code,
            "drafts-superseded"
        );
        assert!(
            receipt.projection.is_none(),
            "a draft write does not own new working bytes"
        );
        deliver(&shared, receipt, cx);
        assert!(cx.read(|cx| shared.read(cx).recovery_failure().is_none()));
        assert_eq!(cx.read(|cx| shared.read(cx).generation), generation);
        assert_eq!(cx.read(|cx| shared.read(cx).view_path()), r1);
        assert_eq!(crate::engine::read_page_sizes(&r1).unwrap().page_count, 2);
        finish_delete(&shared, done, cx);
        assert_eq!(cx.read(|cx| shared.read(cx).view_path()), committed);
        assert_eq!(cx.read(|cx| shared.read(cx).generation), generation + 1);
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn a_crash_after_a_note_and_a_page_change_brings_both_back(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        cx.update(|cx| {
            shared.update(cx, |doc, _| {
                let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                note.text = "Before the page change".into();
                let edits = doc.edits.as_mut().unwrap();
                edits.accept_sticky(note).unwrap();
            })
        });
        let deleted = delete_second_page(&shared, cx);
        finish_delete(&shared, deleted, cx);
        let receipt = write_receipt(&shared, cx);
        deliver(&shared, receipt, cx);

        // The app is killed here: only the disk speaks for the document.
        let id = cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().directory_id());
        let store = Store::open(&root.path().join("store")).unwrap();
        let recover = || {
            let directory =
                crate::store::directory::DocumentDirectory::open(&store, id.as_ref().unwrap())
                    .unwrap();
            PilotEdit::recover(
                root.path().join("Combined.pdf"),
                &store,
                directory,
                "tab",
                |_| Some(PAGE),
            )
        };
        let check = |edits: PilotEdit| {
            assert!(edits.dirty());
            let path = edits.working().unwrap().path.clone();
            assert_eq!(crate::engine::read_page_sizes(&path).unwrap().page_count, 1);
            let notes = PilotEdit::read_annotations(&path).unwrap();
            assert_eq!(notes.len(), 1);
            assert_eq!(notes[0].fields["contents"], "Before the page change");
        };
        check(recover().unwrap().0);

        // Earlier versions left a record without edits beside the finished working copy.
        let mut directory =
            crate::store::directory::DocumentDirectory::open(&store, id.as_ref().unwrap()).unwrap();
        // The note is in the working copy, so no record may bring it back a second time.
        if let Some(record) = directory.drafts().unwrap() {
            let payload = &record["annotationRecovery"]["payload"];
            assert_eq!(payload["entities"], serde_json::json!([]));
            assert_eq!(payload["drafts"], serde_json::json!([]));
        }
        let revision = directory.snapshot().current.as_ref().unwrap().id;
        let empty = serde_json::json!({"annotationRecovery": {
            "artifactId": "document-drafts", "documentInstanceId": id, "workingCopyRef": null,
            "workingByteRevision": revision.to_string(), "annotationMutationGeneration": 4,
            "payload": {
                "version": 3, "annotationReadRevision": revision.to_string(),
                "annotationMutationGeneration": 4, "changedFields": {}, "heldFields": {},
                "metadata": {}, "entities": [], "drafts": []
            }
        }});
        directory
            .set_drafts(
                Some(revision),
                Some(empty),
                crate::store::directory::DraftGuard::default(),
            )
            .unwrap();
        drop(directory);
        check(recover().unwrap().0);
    }

    /// Undo in one view of a page deletion that a Save, with later ink, already published: every view
    /// learns of the new bytes and where its pages went, and the file waits for the next Save.
    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn undo_across_a_save_moves_every_linked_view(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let target = root.path().join("Published.pdf");
        let deleted = delete_second_page(&shared, cx);
        finish_delete(&shared, deleted, cx);
        // What a view does after a change of the bytes: read the current ones again.
        let reread = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                shared.update(cx, |doc, _| {
                    let edits = doc.edits.as_mut().unwrap();
                    // After a Save the published file itself holds the current bytes.
                    let path = edits
                        .working()
                        .map_or_else(|| target.clone(), |lease| lease.path.clone());
                    let count = crate::engine::read_page_sizes(&path).unwrap().page_count;
                    let revision = doc.revision.clone();
                    let read = PilotEdit::read_annotations(&path).unwrap();
                    edits
                        .import_with_pages(read, &revision, &vec![PAGE; count as usize])
                        .unwrap();
                    count
                })
            })
        };
        assert_eq!(reread(cx), 1);
        let ticket = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                note.text = "After the page change".into();
                doc.edits.as_mut().unwrap().accept_sticky(note).unwrap();
                let revision = doc.revision.clone();
                let intent = SaveIntent::SaveAs {
                    path: target.clone(),
                    fact: None,
                };
                doc.begin_save(intent, &revision, Arc::from([PAGE]), cx)
                    .unwrap()
                    .unwrap()
            })
        });
        let done = ticket.run();
        cx.update(|cx| shared.update(cx, |doc, cx| doc.finish_save(done, cx).unwrap()));
        assert_eq!(reread(cx), 1);
        let published = std::fs::read(&target).unwrap();

        let step = |undo: bool, times: usize, cx: &mut TestAppContext| {
            let before = cx.read(|cx| shared.read(cx).generation);
            for _ in 0..times {
                cx.update(|cx| {
                    shared.update(cx, |doc, cx| {
                        use crate::{history::ledger::Direction, pilot_edit::Step};
                        let mut edits = doc.edits.clone().unwrap();
                        let direction = if undo {
                            Direction::Undo
                        } else {
                            Direction::Redo
                        };
                        match edits.begin_step(direction, false).unwrap() {
                            Step::Done(changed) => {
                                assert!(changed);
                                doc.set_edits("left", edits, cx);
                            }
                            Step::File(ticket) => doc.run_step(*ticket, None, cx).unwrap().detach(),
                        }
                    })
                });
                cx.run_until_parked();
            }
            cx.run_until_parked();
            let count = reread(cx);
            cx.read(|cx| {
                let doc = shared.read(cx);
                assert!(doc.generation > before, "the other view reads again");
                let map = doc.moves_since(before).ok().unwrap().unwrap();
                (count, map.map(0), map.map(1))
            })
        };
        assert_eq!(step(true, 2, cx).0, 2);
        assert_eq!(std::fs::read(&target).unwrap(), published);
        let (count, first, second) = step(false, 1, cx);
        assert_eq!((count, first, second), (1, Some(0), None));
        assert_eq!(std::fs::read(&target).unwrap(), published);
    }

    /// A file step reads whole files. The UI thread starts it without the directory, holds edits
    /// meanwhile, and every view follows when it is done.
    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn a_file_step_leaves_the_ui_thread_free(cx: &mut TestAppContext) {
        use crate::{history::ledger::Direction, pilot_edit::Step};
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let deleted = delete_second_page(&shared, cx);
        finish_delete(&shared, deleted, cx);
        cx.run_until_parked();
        let begin = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                shared.update(cx, |doc, cx| {
                    let mut edits = doc.edits.clone().unwrap();
                    let Step::File(ticket) = edits.begin_step(Direction::Undo, false).unwrap()
                    else {
                        panic!("a file step needs a worker");
                    };
                    doc.run_step(*ticket, None, cx)
                })
            })
        };
        let generation = cx.read(|cx| shared.read(cx).generation);
        let edits = cx.read(|cx| shared.read(cx).edits.clone().unwrap());
        // A worker holds the directory: starting must not wait for it.
        let task = edits.with_directory_held_for_test(|| begin(cx).unwrap());
        cx.update(|cx| {
            shared.update(cx, |doc, _| {
                assert!(doc.paging() && !doc.edits.as_ref().unwrap().editable());
                assert_eq!(doc.generation, generation);
                let refused = doc
                    .edits
                    .clone()
                    .unwrap()
                    .begin_step(Direction::Undo, false);
                assert_eq!(refused.err().unwrap().code, "busy");
            })
        });
        cx.run_until_parked();
        futures::executor::block_on(task).unwrap();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(!doc.paging() && doc.generation == generation + 1);
            assert!(doc.edits.as_ref().unwrap().can_redo());
            assert_eq!(
                crate::engine::read_page_sizes(&doc.view_path())
                    .unwrap()
                    .page_count,
                2
            );
        });
    }

    /// Records a real revision of the store as the deletion of the second page.
    fn record_deletion(root: &Path, doc: &mut SharedDocument, cx: &mut Context<SharedDocument>) {
        let candidate = root.join("candidate.pdf");
        std::fs::write(&candidate, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let mut edits = doc.edits.clone().unwrap();
        let basis = edits.ocr_basis().unwrap();
        let notes = NoteDrafts::new();
        edits
            .adopt_ocr(&basis, &doc.revision, &candidate, &notes, &|| false)
            .unwrap();
        edits.apply_pages_for_test(PageMap::delete(2, &[1]).unwrap(), Vec::new());
        doc.set_edits("left", edits, cx);
    }

    #[cfg(unix)]
    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn assistant_delete_records_the_removal_without_a_later_draft_write(cx: &mut TestAppContext) {
        use crate::store::directory::DocumentDirectory;
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let task = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                // Only the page worker can write. Reopen its result before any draft persistence.
                doc.persist = false;
                doc.run_pages(
                    PageOp::Delete { pages: vec![1] },
                    Arc::from([PAGE; 2]),
                    doc.generation,
                    true,
                    cx,
                )
                .unwrap()
            })
        });
        cx.run_until_parked();
        assert!(matches!(
            futures::executor::block_on(task).unwrap(),
            Paged::Done { .. }
        ));
        let id = cx.read(|cx| shared.read(cx).directory.clone().unwrap());
        let store = Store::open(&root.path().join("store")).unwrap();
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert_eq!(directory.snapshot().removed_by_assistant(), 1);
    }

    /// The change itself starts a write of the drafts, and the Assistant's mark comes while it runs. The
    /// mark still reaches the disk, so that the next start asks before a Save.
    #[gpui::test]
    fn the_assistants_removal_is_stored_though_a_write_runs(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.persist = true;
                let read = doc.generation;
                record_deletion(root.path(), doc, cx);
                assert!(doc.drafts.writing);
                doc.changed_by_agent(read, cx);
            })
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(doc.drafts.failure.is_none() && !doc.drafts.writing);
            assert_eq!(doc.agent_removals(), [(doc.generation, 1)]);
            assert_eq!(doc.edits.as_ref().unwrap().removed_by_assistant(), 1);
        });
    }

    /// An Assistant's Redo that takes pages out again is its own removal, wherever the step ran, so its
    /// Save asks. The user's is not.
    #[gpui::test]
    fn file_undo_rechecks_edits_opened_after_the_question(cx: &mut TestAppContext) {
        use crate::{history::ledger::Direction, pilot_edit::Step};
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                record_deletion(root.path(), doc, cx);
                for kind in ["note", "ime", "picture"] {
                    let Step::File(ticket) = doc
                        .edits
                        .clone()
                        .unwrap()
                        .begin_step(Direction::Undo, false)
                        .unwrap()
                    else {
                        panic!()
                    };
                    let view = cx.entity_id();
                    let _picture = if kind == "picture" {
                        Some(doc.reserve_picture(doc.generation, cx).unwrap())
                    } else {
                        let mut n = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                        if kind == "note" {
                            n.text = "pending".into();
                        }
                        doc.sync_cards("other", view, vec![(n, kind == "ime")], cx);
                        None
                    };
                    assert_eq!(
                        doc.run_step(*ticket, None, cx).err().unwrap().code,
                        if kind == "picture" { "picture" } else { "note" }
                    );
                    assert!(!doc.paging());
                    doc.sync_cards("other", view, vec![], cx);
                }
            })
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_page_deletion_the_assistant_redoes_is_its_removal(cx: &mut TestAppContext) {
        use crate::{
            history::ledger::Direction, pilot_edit::Step, store::directory::DocumentDirectory,
        };
        for by_agent in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let shared = open_generated(root.path(), cx);
            cx.update(|cx| shared.update(cx, |doc, _| doc.persist = true));
            cx.update(|cx| {
                shared.update(cx, |doc, cx| {
                    record_deletion(root.path(), doc, cx);
                })
            });
            cx.run_until_parked();
            // Hold a reader draft until Redo brings back the very revision it names.
            let delayed = queue_draft(&shared, cx);
            assert_eq!(delayed.edits.removed_by_assistant(), 0);
            let step = |direction: Direction, commit: Option<Commit>, cx: &mut TestAppContext| {
                let task = cx.update(|cx| {
                    shared.update(cx, |doc, cx| {
                        let mut edits = doc.edits.clone().unwrap();
                        let Step::File(ticket) = edits.begin_step(direction, false).unwrap() else {
                            panic!("a file step needs a worker");
                        };
                        doc.run_step(*ticket, commit, cx).unwrap()
                    })
                });
                cx.run_until_parked();
                futures::executor::block_on(task).unwrap();
            };
            step(Direction::Undo, None, cx);
            let before = cx.read(|cx| {
                let doc = shared.read(cx);
                assert!(doc.agent_removals().is_empty());
                doc.edits.as_ref().unwrap().content()
            });
            let commit = Commit::default();
            step(Direction::Redo, by_agent.then(|| commit.clone()), cx);
            cx.run_until_parked();
            cx.read(|cx| {
                let edits = shared.read(cx).edits.as_ref().unwrap();
                assert_eq!(edits.file_revision(), delayed.edits.file_revision());
            });
            let receipt = delayed.run_attempt();
            // Reopen before the app gets the receipt and can schedule another write.
            let again = cx.update(|cx| {
                let id = shared.read(cx).directory.clone().unwrap();
                let store = Store::open(&root.path().join("store")).unwrap();
                let directory = DocumentDirectory::open(&store, &id).unwrap();
                let name = root.path().join("Combined.pdf");
                let (edits, notes) =
                    PilotEdit::recover(name.clone(), &store, directory, "tab", |_| None)
                        .ok()
                        .unwrap();
                crate::workspace::document::recovered(name, edits, notes, cx)
            });
            cx.read(|cx| {
                let kept = again.read(cx).agent_removals();
                let pages = kept.iter().map(|(_, pages)| *pages).collect::<Vec<_>>();
                assert_eq!(pages, if by_agent { vec![1] } else { vec![] });
            });
            deliver(&shared, receipt, cx);
            cx.run_until_parked();
            cx.read(|cx| {
                let doc = shared.read(cx);
                let after = doc.edits.as_ref().unwrap().content();
                if by_agent {
                    assert_eq!(doc.agent_removals(), [(doc.generation, 1)]);
                    assert_eq!(commit.get(), Some(&Committed { before, after }));
                } else {
                    assert!(doc.agent_removals().is_empty());
                }
            });
        }
    }

    #[gpui::test]
    fn ordinary_draft_receipt_keeps_the_same_generation_and_existing_private_lease(
        cx: &mut TestAppContext,
    ) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let before = cx.read(|cx| shared.read(cx).view_path());
        let generation = cx.read(|cx| shared.read(cx).generation);
        let wanted = cx.update(|cx| {
            shared.update(cx, |doc, _| {
                let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                note.text = "Persisted note".into();
                doc.edits.as_mut().unwrap().accept_sticky(note).unwrap();
                doc.edits.as_ref().unwrap().generation()
            })
        });
        let receipt = write_receipt(&shared, cx);
        assert!(receipt.projection.is_none());
        deliver(&shared, receipt, cx);
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert_eq!(doc.generation, generation);
            assert_eq!(doc.view_path(), before);
            assert_eq!(doc.drafts.stored.as_ref().unwrap().generation, wanted);
            assert!(!doc.drafts.writing);
        });
    }

    #[gpui::test]
    fn prior_draft_receipt_does_not_restore_the_pre_save_as_owner(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let first = write_receipt(&shared, cx);
        deliver(&shared, first, cx);
        let receipt = write_receipt(&shared, cx);
        let projected = std::rc::Rc::new(std::cell::Cell::new(None));
        let seen = projected.clone();
        let _watch = cx.update(|cx| {
            cx.observe(&shared, move |shared, cx| {
                seen.set(Some(shared.read(cx).generation));
            })
        });
        let target = root.path().join("Published.pdf");
        let ticket = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.begin_save(
                    SaveIntent::SaveAs {
                        path: target.clone(),
                        fact: None,
                    },
                    "",
                    Arc::from([PAGE; 2]),
                    cx,
                )
                .unwrap()
                .unwrap()
            })
        });
        let done = ticket.run();
        cx.update(|cx| shared.update(cx, |doc, cx| doc.finish_save(done, cx).unwrap()));
        let saved_generation = cx.read(|cx| shared.read(cx).generation);
        assert_eq!(projected.take(), Some(saved_generation));
        deliver(&shared, receipt, cx);
        assert_eq!(projected.get(), None, "the pre-save receipt expired");
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert_eq!(doc.generation, saved_generation);
            // Windows temp folders are spelled `RUNNER~1`; the app gives the full name.
            let named = crate::store::fsio::resolve_destination(&target).unwrap();
            assert_eq!(doc.published_path(), Some(named.as_path()));
            // Reading positions after this Save As belong to the file it wrote.
            let written = crate::store::witness::path_fact(&named).unwrap().unwrap();
            assert_eq!(
                doc.version()
                    .and_then(crate::store::witness::size_and_mtime),
                crate::store::witness::size_and_mtime(&written)
            );
            assert!(!doc.requires_save_as);
        });
        assert_eq!(
            std::fs::read(target).unwrap(),
            crate::whiteboard::build_blank_pdf(2)
        );
    }

    fn reopen_generated(root: &Path, id: &str) -> (PilotEdit, NoteDrafts) {
        let store = Store::open(&root.join("store")).unwrap();
        let directory = crate::store::directory::DocumentDirectory::open(&store, id).unwrap();
        PilotEdit::recover(
            root.join("Combined.pdf"),
            &store,
            directory,
            "right",
            |_| Some(PAGE),
        )
        .unwrap()
    }

    fn recovered_note(root: &Path, id: &str) -> Option<String> {
        reopen_generated(root, id)
            .1
            .for_tab("right")
            .next()
            .map(|note| note.text.clone())
    }

    fn recognized(root: &Path) -> std::path::PathBuf {
        let candidate = root.join("Recognized.pdf");
        let mut bytes = crate::whiteboard::build_blank_pdf(2);
        bytes.extend_from_slice(b"\n% replacement revision\n");
        std::fs::write(&candidate, bytes).unwrap();
        candidate
    }

    #[test]
    fn shorter_valid_prefix_is_not_the_admitted_pdf() {
        use std::fs;
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("incremental.pdf");
        let prefix = crate::whiteboard::build_blank_pdf(1);
        let mut original = prefix.clone();
        original.extend_from_slice(b"\n% saved revision\n");
        fs::write(&input, &original).unwrap();
        let stamp = fs::metadata(&input).unwrap().modified().unwrap();
        let edits = PilotEdit::new(input.clone(), None);
        edits.remember_content(u64::MAX);
        let basis = edits.ocr_basis().unwrap();
        fs::write(&input, &prefix).unwrap();
        let refused = basis.pin(|| true).is_err();
        fs::write(&input, &original).unwrap();
        fs::File::options()
            .write(true)
            .open(&input)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        assert!(refused);
        let basis = edits.ocr_basis().unwrap();
        let copy = basis.pin(|| true).unwrap();
        assert_ne!(copy, &input);
        fs::write(copy, prefix).unwrap();
        assert!(!edits.ocr_holds(&basis));
    }

    #[gpui::test]
    fn stop_releases_a_finished_candidate_while_save_is_stuck(cx: &mut TestAppContext) {
        use crate::ocr::{chooser::Pages, run, session::Outcome};
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let output = crate::jobs::Output::for_test(root.path());
        let path = output.path.clone();
        std::fs::write(&path, crate::whiteboard::build_blank_pdf(2)).unwrap();
        run::NEXT_WRITTEN.with(|slot| {
            *slot.borrow_mut() = Some((
                run::Candidate {
                    output,
                    pages: None,
                },
                Default::default(),
            ))
        });
        let run = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let run = doc.start_ocr(Pages::All { count: 2 }, cx).unwrap();
                doc.saving = true;
                run
            })
        });
        cx.run_until_parked();
        cx.update(|cx| shared.update(cx, |doc, cx| doc.cancel_ocr(cx)));
        cx.run_until_parked();
        assert!(matches!(run.outcome(), Some(Outcome::Cancelled)));
        crate::jobs::cleanup_done();
        assert!(!path.exists());
        assert!(cx.read(|cx| shared.read(cx).during_save.is_none()));
    }

    #[gpui::test]
    fn queued_ocr_leaves_notes_writable_and_stops_before_admission(cx: &mut TestAppContext) {
        use crate::ocr::{chooser::Pages, run, session::Outcome};
        use std::{
            fs, process,
            time::{Duration, Instant},
        };
        const CHILD: &str = "EVB_QUEUED_OCR_CRASH";
        let child = std::env::var_os(CHILD);
        let parent = child.is_none().then(|| tempfile::tempdir().unwrap());
        let folder = if let Some(root) = &parent {
            let output = process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "workspace::document::pages::draft_receipts::queued_ocr_leaves_notes_writable_and_stops_before_admission",
                    "--nocapture",
                ])
                .env(CHILD, root.path())
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(74), "{output:?}");
            let id = fs::read_to_string(root.path().join("id")).unwrap();
            assert_eq!(
                recovered_note(root.path(), &id).as_deref(),
                Some("typed while queued")
            );
            root.path().join("stop")
        } else {
            std::path::PathBuf::from(child.as_ref().unwrap())
        };
        fs::create_dir_all(&folder).unwrap();
        cx.executor().allow_parking();
        let shared = open_generated(&folder, cx);
        cx.run_until_parked();
        let lane = cx.read(|cx| shared.read(cx).lane());
        let mut guard = crate::jobs::files::testing::Guard::new(2, Duration::from_secs(3600));
        guard.hold(folder.join("one/file.pdf"));
        guard.hold(folder.join("two/file.pdf"));
        let output = crate::jobs::Output::for_test(&folder);
        let path = output.path.clone();
        fs::write(&path, crate::whiteboard::build_blank_pdf(2)).unwrap();
        run::NEXT_WRITTEN.with(|slot| {
            *slot.borrow_mut() = Some((
                run::Candidate {
                    output,
                    pages: None,
                },
                Default::default(),
            ))
        });
        let run = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.persist = true;
                doc.start_ocr(Pages::All { count: 2 }, cx).unwrap()
            })
        });
        cx.run_until_parked();
        // Startup and keep-copy requests share the queue. Only one entry
        // may target this generated document's private store.
        let adoption = run.adoption.get().expect("OCR requested admission");
        assert!(adoption.is_queued());
        assert_eq!(guard.waiting_for(&lane), 1);
        let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        note.text = "typed while queued".into();
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                fs::write(folder.join("id"), doc.directory().unwrap()).unwrap();
                doc.set_note("right", Some(note), cx);
            })
        });
        cx.run_until_parked();
        if child.is_some() {
            process::exit(74);
        }
        cx.update(|cx| shared.update(cx, |doc, cx| doc.cancel_ocr(cx)));
        let until = Instant::now() + Duration::from_secs(5);
        while (run.outcome().is_none() || path.exists()) && Instant::now() < until {
            cx.run_until_parked();
            std::thread::yield_now();
        }
        assert!(matches!(run.outcome(), Some(Outcome::Cancelled)));
        assert!(!adoption.is_queued());
        assert_eq!(guard.waiting_for(&lane), 0);
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(doc.during_save.is_none());
            assert_eq!(
                doc.edits.as_ref().unwrap().ocr_basis().unwrap().revision(),
                1
            );
        });
        assert!(!path.exists());
    }

    #[gpui::test]
    fn admitted_ordinary_write_invalidates_the_old_handover_proof(cx: &mut TestAppContext) {
        use std::{sync::mpsc, time::Duration};
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let original = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        let change = |text: &str, cx: &mut TestAppContext| {
            let mut note = original.clone();
            note.text = text.into();
            cx.update(|cx| shared.update(cx, |doc, cx| doc.set_note("right", Some(note), cx)));
        };
        change("A", cx);
        deliver(&shared, write_receipt(&shared, cx), cx);
        cx.run_until_parked();
        let id = cx.read(|cx| shared.read(cx).directory().unwrap());
        assert_eq!(recovered_note(root.path(), &id).as_deref(), Some("A"));
        change("B", cx);
        let writer = queue_draft(&shared, cx);
        let during = crate::pilot_edit::DuringSave::new(writer.edits.clone());
        let (ready, admitted) = mpsc::channel();
        let (resume, proceed) = mpsc::channel();
        let limit = Duration::from_secs(15);
        let task = std::thread::spawn(move || {
            crate::store::drill::testing::on("commit", move || {
                ready.send(()).unwrap();
                proceed.recv_timeout(limit).unwrap();
                Ok(())
            });
            writer.run()
        });
        admitted.recv_timeout(limit).unwrap();
        change("A", cx);
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.persist = true;
                doc.handover(during, cx);
            })
        });
        resume.send(()).unwrap();
        deliver(&shared, task.join().unwrap(), cx);
        assert_eq!(recovered_note(root.path(), &id).as_deref(), Some("B"));
        let mut flush = cx.update(|cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
        cx.run_until_parked();
        assert_eq!(flush.try_recv().unwrap(), None);
        cx.update(|cx| shared.update(cx, |doc, cx| doc.end_handover(cx, true)));
        cx.run_until_parked();
        assert_eq!(flush.try_recv().unwrap(), Some(true));
        assert_eq!(recovered_note(root.path(), &id).as_deref(), Some("A"));
    }

    #[gpui::test]
    fn ordinary_flush_refuses_a_partial_picture(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(16, 8)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let picture = PilotEdit::image_draft(0, PAGE, png.get_ref()).unwrap();
        let (lease, mut flush) = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let lease = doc.reserve_picture(doc.generation, cx).unwrap();
                doc.edits
                    .as_mut()
                    .unwrap()
                    .accept_image(picture.clone())
                    .unwrap();
                doc.set_picture(&lease, Some(picture), cx);
                doc.persist = true;
                (lease, doc.flush_drafts(cx))
            })
        });
        cx.run_until_parked();
        assert_eq!(flush.try_recv().unwrap(), Some(false));
        let mut complete = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.set_picture(&lease, None, cx);
                doc.flush_drafts(cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(complete.try_recv().unwrap(), Some(true));
    }

    #[gpui::test]
    fn shutdown_flush_waits_for_the_note_across_ocr_handover(cx: &mut TestAppContext) {
        for outcome in ["cancel", "complete", "refuse"] {
            let root = tempfile::tempdir().unwrap();
            let shared = open_generated(root.path(), cx);
            let (edits, revision, id) = cx.read(|cx| {
                let doc = shared.read(cx);
                (
                    doc.edits.clone().unwrap(),
                    doc.revision.clone(),
                    doc.directory().unwrap(),
                )
            });
            let basis = edits.ocr_basis().unwrap();
            let stopped = std::cell::Cell::new(false);
            let mut pending = None;
            let adopted = edits.apply_ocr(
                &basis,
                &revision,
                &recognized(root.path()),
                || {
                    let during = crate::pilot_edit::DuringSave::new(edits.clone());
                    let mut flush = cx.update(|cx| {
                        shared.update(cx, |doc, cx| {
                            doc.persist = true;
                            doc.handover(during.clone(), cx);
                            let mut note =
                                NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                            note.text = "typed after the reply".into();
                            doc.set_note("right", Some(note), cx);
                            doc.flush_drafts(cx)
                        })
                    });
                    // The worker has no side file yet. Let every scheduled writer and
                    // the shutdown request finish whatever they can do without it.
                    cx.run_until_parked();
                    assert_eq!(flush.try_recv().unwrap(), None, "{outcome}");
                    assert_eq!(recovered_note(root.path(), &id), None);
                    pending = Some(flush);
                    stopped.set(outcome == "cancel");
                    if outcome == "refuse" {
                        crate::store::drill::testing::on("meanwhile", || {
                            Err(std::io::ErrorKind::StorageFull.into())
                        });
                    }
                    Some(during)
                },
                None,
                &|| stopped.get(),
            );
            crate::store::drill::testing::clear();
            let mut flush = pending.unwrap();
            cx.run_until_parked();
            if outcome == "complete" {
                let adopted = adopted.unwrap();
                assert_eq!(
                    recovered_note(root.path(), &id).as_deref(),
                    Some("typed after the reply")
                );
                assert_eq!(flush.try_recv().unwrap(), Some(true));
                cx.update(|cx| {
                    shared.update(cx, |doc, cx| {
                        doc.end_handover(cx, false);
                        doc.bytes_committed(adopted, cx);
                    })
                });
            } else {
                assert_eq!(
                    adopted.unwrap_err().code,
                    if outcome == "cancel" {
                        "cancelled"
                    } else {
                        "drafts"
                    }
                );
                let refused = outcome == "refuse";
                assert_eq!(flush.try_recv().unwrap(), refused.then_some(false));
                cx.update(|cx| shared.update(cx, |doc, cx| doc.end_handover(cx, true)));
                if refused {
                    flush = cx.update(|cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
                }
                assert_eq!(flush.try_recv().unwrap(), None);
                cx.run_until_parked();
                assert_eq!(
                    recovered_note(root.path(), &id).as_deref(),
                    Some("typed after the reply")
                );
                assert_eq!(flush.try_recv().unwrap(), Some(true));
            }
        }
    }

    #[gpui::test]
    fn refused_first_ocr_write_retires_both_delayed_writers(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        note.text = "old".into();
        cx.update(|cx| shared.update(cx, |doc, cx| doc.set_note("right", Some(note.clone()), cx)));
        let old = queue_draft(&shared, cx);
        let edits = old.edits.clone();
        let basis = edits.ocr_basis().unwrap();
        let during = crate::pilot_edit::DuringSave::new(edits.clone());
        let id = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.persist = true;
                doc.handover(during.clone(), cx);
                doc.directory().unwrap()
            })
        });
        crate::store::drill::testing::on("meanwhile", || {
            Err(std::io::ErrorKind::StorageFull.into())
        });
        let result = edits.apply_ocr(
            &basis,
            &old.revision,
            &recognized(root.path()),
            || Some(during.clone()),
            None,
            &|| false,
        );
        crate::store::drill::testing::clear();
        assert!(result.is_err());
        note.text = "newest".into();
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.set_note("right", Some(note), cx);
                doc.end_handover(cx, true);
            })
        });
        cx.run_until_parked();
        assert_eq!(recovered_note(root.path(), &id).as_deref(), Some("newest"));
        let _ = old.run();
        assert_eq!(during.write(), None);
        assert_eq!(recovered_note(root.path(), &id).as_deref(), Some("newest"));
    }

    #[test]
    fn ocr_without_copy_room_reads_in_place_and_refuses_a_changed_book() {
        let root = tempfile::tempdir().unwrap();
        let input = recognized(root.path());
        crate::store::drill::testing::let_time_pass();
        let edits = PilotEdit::new(input.clone(), None);
        let basis = edits.ocr_basis().unwrap();
        crate::store::ROOM.set(Some(false));
        crate::store::fsio::NO_CLONE.set(true);
        let read = basis.pin(|| true);
        crate::store::fsio::NO_CLONE.set(false);
        crate::store::ROOM.set(None);
        crate::store::drill::testing::clear();
        assert_eq!(read.unwrap(), &input);
        std::fs::write(&input, crate::whiteboard::build_blank_pdf(1)).unwrap();
        assert!(!edits.ocr_holds(&basis));
    }

    #[gpui::test]
    fn a_picture_waits_with_the_candidate_until_removed(cx: &mut TestAppContext) {
        use crate::ocr::{
            chooser::Pages,
            run,
            session::{Outcome, Status},
        };
        cx.executor().allow_parking();
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(16, 8, image::Rgba([7, 42, 90, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let picture = PilotEdit::image_draft(0, PAGE, png.get_ref()).unwrap();
        let output = crate::jobs::Output::for_test(root.path());
        let path = output.path.clone();
        std::fs::write(&path, crate::whiteboard::build_blank_pdf(2)).unwrap();
        run::NEXT_WRITTEN.with(|slot| {
            *slot.borrow_mut() = Some((
                run::Candidate {
                    output,
                    pages: None,
                },
                Default::default(),
            ))
        });
        let (run, lease) = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let lease = doc.reserve_picture(doc.generation, cx).unwrap();
                doc.edits
                    .as_mut()
                    .unwrap()
                    .accept_image(picture.clone())
                    .unwrap();
                doc.set_picture(&lease, Some(picture), cx);
                (doc.start_ocr(Pages::All { count: 2 }, cx).unwrap(), lease)
            })
        });
        let waiting = || Status::Running(run::Phase::FinishPicture);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while cx.read(|cx| shared.read(cx).ocr.status != waiting())
            && std::time::Instant::now() < until
        {
            cx.run_until_parked();
            std::thread::yield_now();
        }
        assert!(path.exists());
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                assert_eq!(doc.ocr.status, waiting());
                assert!(doc.during_save.is_none());
                doc.set_picture(&lease, None, cx);
            })
        });
        while run.outcome().is_none() && std::time::Instant::now() < until {
            cx.run_until_parked();
            std::thread::yield_now();
        }
        assert!(matches!(run.outcome(), Some(Outcome::Applied { .. })));
    }

    #[test]
    fn published_ocr_source_cannot_switch_between_engine_phases() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("source.pdf");
        let original = crate::whiteboard::build_blank_pdf(2);
        std::fs::write(&input, &original).unwrap();
        let edits = PilotEdit::new(input.clone(), None);
        let basis = edits.ocr_basis().unwrap();
        let pinned = basis.pin(|| true).unwrap();
        assert_eq!(std::fs::read(pinned).unwrap(), original);
        std::fs::write(&input, crate::whiteboard::build_blank_pdf(1)).unwrap();
        assert_eq!(
            std::fs::read(basis.pin(|| true).unwrap()).unwrap(),
            original
        );
        assert!(!edits.ocr_holds(&basis));
        std::fs::write(&input, &original).unwrap();
        assert_eq!(std::fs::read(pinned).unwrap(), original);
    }

    #[gpui::test]
    fn recognized_draft_is_complete_without_a_side_file(cx: &mut TestAppContext) {
        use std::fs;
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let (edits, revision, id) = cx.read(|cx| {
            let doc = shared.read(cx);
            (
                doc.edits.clone().unwrap(),
                doc.revision.clone(),
                doc.directory().unwrap(),
            )
        });
        let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        note.text = "kept across recognition".into();
        let mut notes = NoteDrafts::new();
        notes.insert("right".into(), note);
        let adopted = edits
            .adopt_ocr(
                &edits.ocr_basis().unwrap(),
                &revision,
                &recognized(root.path()),
                &notes,
                &|| false,
            )
            .unwrap();

        // Inspect before opening the store, which itself folds in side files.
        let dir = root.path().join("store/documents").join(id);
        let read = |name: &str| -> serde_json::Value {
            serde_json::from_slice(&fs::read(dir.join(name)).unwrap()).unwrap()
        };
        let manifest = read("manifest.json");
        let drafts = read(manifest["drafts"].as_str().unwrap());
        let recovery = &drafts["annotationRecovery"];
        assert_eq!(recovery["workingByteRevision"], adopted.after.to_string());
        assert_eq!(
            recovery["payload"]["drafts"][0]["text"],
            "kept across recognition"
        );
        assert!(!fs::read_dir(dir).unwrap().any(|file| {
            file.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("drafts-meanwhile-")
        }));
    }

    #[gpui::test]
    fn ocr_interrupted_after_the_second_pane_writes(cx: &mut TestAppContext) {
        use std::{fs, process, sync::mpsc, time::Duration};
        const CHILD: &str = "EVB_TEST_OCR_PANES";
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(16, 8, image::Rgba([7, 42, 90, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let mut picture = PilotEdit::image_draft(0, PAGE, png.get_ref()).unwrap();
        let Some(root) = std::env::var_os(CHILD) else {
            for expected in ["ABC", "A", "", "before-check", "before-regular"] {
                let root = tempfile::tempdir().unwrap();
                let output = process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "workspace::document::pages::draft_receipts::ocr_interrupted_after_the_second_pane_writes", "--nocapture"])
                    .env(CHILD, root.path()).env("EVB_TEST_OCR_NOTE", expected)
                    .output().unwrap();
                assert_eq!(output.status.code(), Some(73), "{output:?}");
                let id = fs::read_to_string(root.path().join("id")).unwrap();
                if expected == "before-regular" {
                    let side = root
                        .path()
                        .join("store/documents")
                        .join(&id)
                        .join("drafts-meanwhile-1.json");
                    let states: serde_json::Value =
                        serde_json::from_slice(&fs::read(side).unwrap()).unwrap();
                    assert_eq!(states.as_object().unwrap().len(), 2);
                }
                if matches!(expected, "before-check" | "before-regular") {
                    assert_eq!(recovered_note(root.path(), &id).as_deref(), Some("A"));
                    continue;
                }
                assert_eq!(
                    recovered_note(root.path(), &id).as_deref(),
                    (!expected.is_empty()).then_some(expected)
                );
                let (mut reopened, _) = reopen_generated(root.path(), &id);
                let path = reopened.working().unwrap();
                assert_eq!(
                    fs::read(&path.path).unwrap(),
                    fs::read(root.path().join("Recognized.pdf")).unwrap()
                );
                reopened
                    .import_with_pages(
                        vec![],
                        &crate::engine::file_revision(&path.path).unwrap(),
                        &[PAGE; 2],
                    )
                    .unwrap();
                let images: Vec<_> = reopened.live().collect();
                assert_eq!(images.len(), 1);
                assert_eq!(images[0].page_index, 1);
                assert_eq!(images[0].image_data_base64(), picture.image_data_base64());
            }
            return;
        };
        let root = Path::new(&root);
        let shared = open_generated(root, cx);
        let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        note.text = "A".into();
        let (edits, revision, during, lease) = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let lease = doc.reserve_picture(doc.generation, cx).unwrap();
                doc.set_picture(&lease, Some(picture.clone()), cx);
                doc.set_note("right", Some(note.clone()), cx);
                doc.persist = true;
                let edits = doc.edits.clone().unwrap();
                fs::write(root.join("id"), doc.directory().unwrap()).unwrap();
                let during = crate::pilot_edit::DuringSave::new(edits.clone());
                doc.handover(during.clone(), cx);
                (edits, doc.revision.clone(), during, lease)
            })
        });
        let basis = edits.ocr_basis().unwrap();
        let candidate = recognized(root);
        let (ready, snapshot) = mpsc::channel();
        let (resume, written) = mpsc::channel();
        let worker = during.clone();
        let limit = Duration::from_secs(15);
        let task = std::thread::spawn(move || {
            if std::env::var("EVB_TEST_OCR_NOTE").unwrap() == "before-check" {
                crate::store::drill::testing::on("ocr-before-source-check", || process::exit(73));
            }
            if std::env::var("EVB_TEST_OCR_NOTE").unwrap() == "before-regular" {
                crate::store::drill::testing::on("ocr-before-regular", || process::exit(73));
            }
            crate::store::drill::testing::on("s2-drafts-written", move || {
                ready.send(()).unwrap();
                written.recv_timeout(limit).unwrap();
                Ok(())
            });
            edits
                .apply_ocr(
                    &basis,
                    &revision,
                    &candidate,
                    || Some(worker),
                    None,
                    &|| false,
                )
                .unwrap();
        });
        snapshot.recv_timeout(limit).unwrap();
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                note.text = "AB".into();
                doc.set_note("right", Some(note.clone()), cx);
                note.text = std::env::var("EVB_TEST_OCR_NOTE").unwrap();
                doc.set_note("right", (!note.text.is_empty()).then_some(note), cx);
                picture.page_index = 1;
                doc.set_picture(&lease, Some(picture), cx);
                assert_eq!(doc.edits.as_ref().unwrap().live().count(), 0);
            })
        });
        assert_eq!(during.write(), Some(true));
        resume.send(()).unwrap();
        task.join().unwrap();
        // No UI receipt, final flush, or destructors.
        process::exit(73);
    }

    /// Return to the protected text while another writer is queued. Neither
    /// its receipt nor the OCR receipt has reached the window at restart.
    #[gpui::test]
    fn ocr_recovers_the_last_note_choice_before_receipts(cx: &mut TestAppContext) {
        for expected in [Some("A"), None, Some("ABC")] {
            let root = tempfile::tempdir().unwrap();
            let shared = open_generated(root.path(), cx);
            let original = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
            let change = |text: Option<&str>, cx: &mut TestAppContext| {
                let mut note = original.clone();
                note.text = text.unwrap_or_default().into();
                cx.update(|cx| {
                    shared.update(cx, |doc, cx| doc.set_note("right", text.map(|_| note), cx))
                });
            };
            change(expected, cx);
            deliver(&shared, write_receipt(&shared, cx), cx);
            change(Some("AB"), cx);
            let queued = queue_draft(&shared, cx);
            let (edits, revision, id) = cx.update(|cx| {
                shared.update(cx, |doc, _| {
                    doc.persist = true;
                    (
                        doc.edits.clone().unwrap(),
                        doc.revision.clone(),
                        doc.directory().unwrap(),
                    )
                })
            });
            let basis = edits.ocr_basis().unwrap();
            let during = crate::pilot_edit::DuringSave::new(edits.clone());
            cx.update(|cx| shared.update(cx, |doc, cx| doc.handover(during.clone(), cx)));
            change(expected, cx);
            assert!(queued.permit.upgrade().is_none());
            let _held = queued.run();
            let candidate = recognized(root.path());
            let adopt = || {
                edits.apply_ocr(
                    &basis,
                    &revision,
                    &candidate,
                    || Some(during.clone()),
                    Some(Default::default()),
                    &|| false,
                )
            };
            crate::store::drill::testing::on("s2-drafts-written", || {
                Err(std::io::ErrorKind::StorageFull.into())
            });
            let refused = adopt();
            crate::store::drill::testing::clear();
            assert!(refused.is_err());
            assert!(edits.ocr_holds(&basis));
            adopt().unwrap();
            assert_eq!(recovered_note(root.path(), &id).as_deref(), expected);
            assert_eq!(adopt().unwrap_err().code, "revision");
        }
    }

    #[gpui::test]
    fn queued_draft_cannot_clear_or_replace_the_record_committed_by_ocr(cx: &mut TestAppContext) {
        use crate::store::manifest::{DOCUMENTS_DIR, MANIFEST_NAME, decode_bytes};
        for old_dirty in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let shared = open_generated(root.path(), cx);
            let (folder, basis, revision) = cx.read(|cx| {
                let doc = shared.read(cx);
                (
                    root.path()
                        .join("store")
                        .join(DOCUMENTS_DIR)
                        .join(doc.directory().unwrap()),
                    doc.edits.as_ref().unwrap().ocr_basis().unwrap(),
                    doc.revision.clone(),
                )
            });
            let record = || {
                let manifest =
                    decode_bytes(&std::fs::read(folder.join(MANIFEST_NAME)).unwrap()).unwrap();
                manifest
                    .drafts
                    .map(|name| (std::fs::read(folder.join(&name)).unwrap(), name))
            };
            let edit = |text: &str, cx: &mut TestAppContext| {
                let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                note.text = text.into();
                cx.update(|cx| {
                    shared.update(cx, |doc, _| {
                        doc.edits.as_mut().unwrap().accept_sticky(note).unwrap()
                    })
                });
            };
            if old_dirty {
                edit("While OCR runs", cx);
                deliver(&shared, write_receipt(&shared, cx), cx);
                assert!(String::from_utf8_lossy(&record().unwrap().0).contains("While OCR runs"));
            }
            let queued = queue_draft(&shared, cx);
            edit("At adoption", cx);
            let candidate = root.path().join("Recognized.pdf");
            let mut bytes = crate::whiteboard::build_blank_pdf(2);
            bytes.extend_from_slice(b"\n% replacement revision\n");
            std::fs::write(&candidate, bytes).unwrap();
            let latest = cx.read(|cx| shared.read(cx).edits.clone().unwrap());
            let adopted = latest
                .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
                .unwrap();
            let committed = record().unwrap();
            assert!(String::from_utf8_lossy(&committed.0).contains("At adoption"));

            // The old permit is still live. The disk already holds the new bytes; the UI does not.
            edit("Typed before settlement", cx);
            let mut flush = cx.update(|cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
            assert_eq!(flush.try_recv().unwrap(), None);
            let receipt = queued.run_attempt();
            assert_eq!(
                record(),
                Some(committed),
                "stale draft changed the OCR commit"
            );
            assert!(
                receipt.result.is_err(),
                "a skipped write must not confirm a shutdown flush"
            );
            deliver(&shared, receipt, cx);
            assert_eq!(flush.try_recv().unwrap(), Some(false));
            cx.update(|cx| shared.update(cx, |doc, cx| doc.bytes_committed(adopted, cx)));
            deliver(&shared, write_receipt(&shared, cx), cx);
            assert!(
                String::from_utf8_lossy(&record().unwrap().0).contains("Typed before settlement")
            );
        }
    }

    /// The older draft was read back, but it is not what the directory holds now.
    #[gpui::test]
    fn an_older_writer_does_not_prove_a_newer_draft(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let deliver = |receipt: Receipt, proven, cx: &mut TestAppContext| {
            cx.update(|cx| {
                shared.update(cx, |doc, cx| {
                    let Receipt {
                        permit,
                        wanted,
                        result,
                        projection,
                    } = receipt;
                    doc.settle_draft_receipt(permit, wanted, proven, result, projection, cx);
                    doc.unsaved_work_proven()
                })
            })
        };
        let older = write_receipt(&shared, cx);
        cx.update(|cx| {
            shared.update(cx, |doc, _| {
                doc.drafts.reset();
            })
        });
        let newer = write_receipt(&shared, cx);
        assert!(!deliver(newer, false, cx), "written, but not read back");
        assert!(!deliver(older, true, cx));
        let read_back = write_receipt(&shared, cx);
        assert!(deliver(read_back, true, cx));
    }

    /// The OCR adoption uses the same real store and changes its file revision. Its
    /// resulting history crosses the shared document's common generation fence.
    #[gpui::test]
    fn delayed_ordinary_draft_cannot_replace_an_adopted_ocr_revision(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let shared = open_generated(root.path(), cx);
        let receipt = write_receipt(&shared, cx);
        let candidate = root.path().join("Recognized.pdf");
        let mut bytes = crate::whiteboard::build_blank_pdf(2);
        bytes.extend_from_slice(b"\n% synthetic recognition candidate\n");
        std::fs::write(&candidate, &bytes).unwrap();
        let (mut edits, revision) = cx.read(|cx| {
            let doc = shared.read(cx);
            (doc.edits.clone().unwrap(), doc.revision.clone())
        });
        let basis = edits.ocr_basis().unwrap();
        let adopted = edits
            .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
            .unwrap();
        edits.ocr_adopted(adopted);
        cx.update(|cx| shared.update(cx, |doc, cx| doc.set_edits("tab", edits, cx)));
        let committed = cx.read(|cx| shared.read(cx).view_path());
        let generation = cx.read(|cx| shared.read(cx).generation);
        assert_eq!(std::fs::read(&committed).unwrap(), bytes);
        deliver(&shared, receipt, cx);
        assert_eq!(cx.read(|cx| shared.read(cx).view_path()), committed);
        assert_eq!(cx.read(|cx| shared.read(cx).generation), generation);
        assert_eq!(std::fs::read(committed).unwrap(), bytes);
    }

    /// Settling a first draft that switches the document to a private working copy advances
    /// `generation` so every view reopens it, while keeping the settled draft receipt intact.
    #[gpui::test]
    fn first_draft_switching_to_working_copy_advances_generation_and_keeps_receipt(
        cx: &mut TestAppContext,
    ) {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        let open_file = |name: &str, bytes: &[u8], cx: &mut TestAppContext| {
            let path = root.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            let revision = crate::engine::file_revision(&path).unwrap();
            let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
            edits.import(vec![], &revision).unwrap();
            let shared = cx.update(|cx| {
                session::tests::test_session(cx);
                cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx))
            });
            (path, shared)
        };
        let add_note = |shared: &Entity<SharedDocument>, cx: &mut TestAppContext| {
            let mut note = NoteDraft::sticky(0, PAGE, [80., 700.], "#ffd400").unwrap();
            note.text = "First draft".into();
            cx.update(|cx| {
                shared.update(cx, |doc, cx| {
                    doc.set_note("tab", Some(note), cx);
                })
            });
        };

        // Case 1: unchanged file stays on destination (generation does not advance).
        let (stable_path, stable) = open_file("Stable.pdf", b"%PDF-1.4\n% stable\n", cx);
        add_note(&stable, cx);
        let receipt = write_receipt(&stable, cx);
        deliver(&stable, receipt, cx);
        cx.read(|cx| {
            let doc = stable.read(cx);
            assert_eq!(doc.generation, 0);
            assert!(doc.directory().is_some());
            let (view_path, lease) = doc.view_source();
            assert_eq!(
                std::fs::canonicalize(&view_path).unwrap(),
                std::fs::canonicalize(&stable_path).unwrap()
            );
            assert!(lease.is_none());
            assert!(doc.drafts.stored.is_some());
        });

        // Case 2: file moved away before first draft -> working r1.pdf is created and
        // generation advances without dropping the settled draft receipt.
        let moved_bytes = b"%PDF-1.4\n% moved\n";
        let (moved_path, moved) = open_file("Moved.pdf", moved_bytes, cx);
        add_note(&moved, cx);
        std::fs::remove_file(&moved_path).unwrap();
        let receipt = write_receipt(&moved, cx);
        deliver(&moved, receipt, cx);
        cx.read(|cx| {
            let doc = moved.read(cx);
            assert_eq!(doc.generation, 1);
            assert!(doc.directory().is_some());
            let (view_path, lease) = doc.view_source();
            let lease = lease.expect("working revision lease");
            assert_eq!(view_path, lease.path);
            assert_eq!(std::fs::read(&view_path).unwrap(), moved_bytes);
            assert!(doc.lease_for(&moved_path).is_none());
            assert!(doc.lease_for(&view_path).is_some());
            assert!(doc.drafts.stored.is_some());
            assert!(doc.recovery_failure().is_none());
        });

        // Case 3: bytes_committed on a fresh document adopts the full store projection.
        let (ocr_path, ocr_doc) = open_file("Ocr.pdf", b"%PDF-1.4\n% before-ocr\n", cx);
        let candidate = root.path().join("Recognized.pdf");
        let ocr_bytes = b"%PDF-1.4\n% after-ocr\n";
        std::fs::write(&candidate, ocr_bytes).unwrap();
        let (edits, revision) = cx.read(|cx| {
            let doc = ocr_doc.read(cx);
            (doc.edits.clone().unwrap(), doc.revision.clone())
        });
        let basis = edits.ocr_basis().unwrap();
        let adopted = edits
            .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
            .unwrap();
        cx.update(|cx| {
            ocr_doc.update(cx, |doc, cx| {
                doc.bytes_committed(adopted, cx);
            })
        });
        cx.read(|cx| {
            let doc = ocr_doc.read(cx);
            assert_eq!(doc.generation, 1);
            assert!(doc.directory().is_some());
            let (view_path, lease) = doc.view_source();
            let lease = lease.expect("OCR revision lease");
            assert_eq!(view_path, lease.path);
            assert_ne!(view_path, ocr_path);
            assert_eq!(std::fs::read(&view_path).unwrap(), ocr_bytes);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;

    fn step(
        document: &mut SharedDocument,
        map: PageMap,
        key: u64,
        by_agent: bool,
        cx: &mut Context<SharedDocument>,
    ) {
        let read = document.generation;
        document.generation += 1;
        document.moved(Some(Arc::new(map)), Some(key));
        if by_agent {
            document.changed_by_agent(read, cx);
        }
    }

    #[gpui::test]
    fn only_the_assistants_removals_that_still_stand_are_counted(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::workspace::session::tests::test_session(cx);
        });
        let document = cx.new(|cx| SharedDocument::new("book.pdf".into(), String::new(), None, cx));
        document.update(cx, |document, cx| {
            let removal = PageMap::delete(5, &[1, 2]).unwrap();
            step(document, removal.clone(), 1, false, cx);
            assert!(document.agent_removals().is_empty(), "the user's own");
            // An Assistant step that moved no page leaves the user's change the user's.
            document.changed_by_agent(document.generation, cx);
            assert!(document.agent_removals().is_empty());

            step(document, PageMap::delete(3, &[0]).unwrap(), 2, true, cx);
            assert_eq!(document.agent_removals(), [(2, 1)]);
            // Undone, whoever did it, there is nothing left to ask; redone by the Assistant, there is.
            step(
                document,
                PageMap::delete(3, &[0]).unwrap().invert(),
                2,
                false,
                cx,
            );
            assert!(document.agent_removals().is_empty());
            step(document, PageMap::delete(3, &[0]).unwrap(), 2, true, cx);
            assert_eq!(document.agent_removals(), [(4, 1)]);
            // Moving pages takes none out.
            step(document, PageMap::reorder(&[1, 0]).unwrap(), 3, true, cx);
            assert_eq!(document.agent_removals().len(), 1);
        });
    }

    #[gpui::test]
    fn only_an_undone_change_gives_a_page_its_place_back(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::workspace::session::tests::test_session(cx);
        });
        let document = cx.new(|cx| SharedDocument::new("book.pdf".into(), String::new(), None, cx));
        document.update(cx, |document, cx| {
            let (first, second) = (
                PageMap::delete(5, &[0]).unwrap(),
                PageMap::delete(4, &[2]).unwrap(),
            );
            step(document, first.clone(), 1, false, cx);
            step(document, second.clone(), 2, false, cx);
            step(document, second.invert(), 2, false, cx);
            assert_eq!(document.kept_since(0).unwrap(), first);
            step(document, first.invert(), 1, false, cx);
            assert_eq!(document.kept_since(0).unwrap(), PageMap::identity(5));
            // A page split in two is whole again, whichever half stood where.
            let halves = PageMap::split(5, &[0, 3]).unwrap();
            let step_five = [halves.clone(), halves.invert(), halves.clone()];
            for (map, whole) in step_five.into_iter().zip([false, true, false]) {
                step(document, map, 5, false, cx);
                let kept = document.kept_since(0).unwrap();
                assert_eq!(kept == PageMap::identity(5), whole);
                assert_eq!(kept.map(3), Some(if whole { 3 } else { 4 }));
            }
            step(document, halves.invert(), 5, false, cx);
            // Another page inserted at the place of the deleted one is not that page.
            step(document, first.clone(), 3, false, cx);
            step(document, PageMap::insert(4, 0, 1).unwrap(), 4, false, cx);
            assert_eq!(document.kept_since(0).unwrap().map(0), None);
        });
    }
}

#[cfg(test)]
mod extraction_limit {
    use super::*;
    use futures::channel::oneshot;

    /// Lets the worker answer `late` after the limit, or never.
    fn after_the_limit(
        late: Option<Result<Written, Error>>,
        cx: &mut gpui::TestAppContext,
    ) -> Result<Written, Error> {
        let (worker, held) = oneshot::channel();
        let stop = Stop::default();
        let task = cx.executor().spawn(async { held.await.unwrap() });
        let (running, executor) = (stop.clone(), cx.executor());
        let ended = cx
            .foreground_executor()
            .spawn(async move { extracted(task, &running, &executor).await });
        cx.run_until_parked();
        assert!(!stop.stopped());
        cx.executor().advance_clock(EXTRACTION_LIMIT);
        cx.run_until_parked();
        assert!(stop.stopped(), "the limit stops the worker");
        assert!(!ended.is_ready(), "the worker has not answered");
        match late {
            Some(late) => assert!(worker.send(late).is_ok()),
            None => cx.executor().advance_clock(EXTRACTION_ANSWER),
        }
        cx.run_until_parked();
        futures::FutureExt::now_or_never(ended).expect("it ends")
    }

    /// The limit can pass while the file is put in its place. Then the file is there, and it is said.
    #[gpui::test]
    fn an_extraction_over_its_limit_ends_as_its_worker_says(cx: &mut gpui::TestAppContext) {
        let written = Written {
            losses: Vec::new(),
            signature_warning: false,
            path: "pages.pdf".into(),
            content: "content-v2:9:".into(),
        };
        let ended = after_the_limit(Some(Ok(written)), cx).unwrap();
        assert_eq!(ended.path, std::path::Path::new("pages.pdf"));

        let stopped = after_the_limit(Some(Err(Error::new("cancelled", ""))), cx).unwrap_err();
        assert_eq!((&*stopped.code, stopped.user_reason), ("extract", None));

        let silent = after_the_limit(None, cx).unwrap_err();
        let unknown = crate::engine::UserReason::PublicationUncertain;
        assert_eq!(silent.user_reason, Some(unknown));
    }
}
