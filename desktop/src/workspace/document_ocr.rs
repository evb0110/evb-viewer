//! The document's OCR run (M20, section 11.1 items 4 and 5). It belongs to the shared document, so
//! it goes on while its tab is in the background and every view shows it. Its validated result is
//! committed once, through the store, on a worker that holds the document's directory as a Save
//! does; a Save of the document waits while it applies.
use super::{SharedDocument, session};
use crate::{
    jobs::{self, files},
    ocr::{
        chooser::Pages,
        run::{self, Event, Finish, Request},
        session::{self as ocr_session, Outcome, Run, Status},
    },
    pilot_edit::{Committed, OcrBasis, PilotEdit},
};
use futures::StreamExt;
use gpui::Context;
use serde_json::json;
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const FULL_DISK_RETRY_STEP: Duration = Duration::from_millis(100);
const FULL_DISK_RETRY_STEPS: usize = 50;

fn ocr_cancelled() -> crate::engine::Error {
    crate::engine::Error::new(
        "cancelled",
        "OCR was stopped before its result was applied.",
    )
}

impl SharedDocument {
    /// Starts OCR of `pages` with the document's chosen settings. Returns the run, or the error
    /// key on refusal.
    pub fn start_ocr(
        &mut self,
        pages: Pages,
        cx: &mut Context<Self>,
    ) -> Result<Arc<Run>, &'static str> {
        if self.ocr.active() {
            return Err("errors.ocr.alreadyRunning");
        }
        if self.saving || self.paging || self.correcting {
            return Err("errors.ocr.disabled");
        }
        let edits = self.edits.as_ref().ok_or("errors.ocr.noDocument")?;
        let basis = edits.ocr_basis().map_err(|error| {
            crate::app_log::error(&format!("cannot start OCR (document basis): {error}"));
            "errors.ocr.noDocument"
        })?;
        let supervisor = jobs::app().map_err(|error| {
            crate::app_log::error(&format!("cannot start OCR (job supervisor): {error}"));
            "errors.ocr.start"
        })?;
        let models = ocr_session::models(cx);
        let request = Request {
            input: basis.input.clone(),
            pages: pages.clone(),
            settings: self.ocr.settings.clone(),
            owner: self.key,
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let handle = run::start(request, models, supervisor, move |event| {
            let _ = tx.unbounded_send(event);
        })
        .map_err(|error| {
            crate::app_log::error(&format!("cannot start OCR worker: {error}"));
            "errors.ocr.start"
        })?;
        self.ocr.own_languages = true;
        crate::shell::settings::Settings::remember_ocr_languages(&self.ocr.settings.languages, cx);
        let run = Run::new(self.ocr.settings.clone(), pages, handle.clone());
        self.ocr.begin(run.clone());
        let admitted = run.clone();
        session::log(
            json!({"event": "ocr-started", "languages": self.ocr.settings.languages}),
            cx,
        );
        let read = basis.revision();
        let basis = Arc::new(basis);
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                let finish = match event {
                    Event::Phase(phase) => {
                        let _ = this.update(cx, |document, cx| {
                            // The candidate's check: a page operation now makes it stale (M18's lane).
                            if phase == run::Phase::Validating {
                                session::log(json!({"event": "ocr-validating"}), cx);
                            }
                            if matches!(document.ocr.status, Status::Running(_)) {
                                let downloading = matches!(phase, run::Phase::Models(_));
                                if downloading
                                    != matches!(
                                        document.ocr.status,
                                        Status::Running(run::Phase::Models(_))
                                    )
                                {
                                    ocr_session::models_changed(cx);
                                }
                                if let run::Phase::Processing { done, total } = phase {
                                    document.ocr.estimate.observe(done, total);
                                }
                                document.ocr.status = Status::Running(phase);
                                cx.notify();
                            }
                        });
                        continue;
                    }
                    Event::Finished(finish) => finish,
                };
                let candidate = match finish {
                    Finish::Written(candidate, outline) => (candidate, outline),
                    Finish::Cancelled => {
                        let _ = this.update(cx, |document, cx| {
                            document.finish_ocr(&run, Outcome::Cancelled, cx)
                        });
                        return;
                    }
                    // Without a copy to commit, the verdict still speaks of the admitted bytes only.
                    other => {
                        let Ok(edits) = this.read_with(cx, |document, _| document.edits.clone())
                        else {
                            return;
                        };
                        let current = cx
                            .background_executor()
                            .spawn(
                                async move { edits.is_some_and(|edits| edits.ocr_holds(&basis)) },
                            )
                            .await;
                        let _ = this.update(cx, |document, cx| {
                            if handle.cancelled() {
                                document.finish_ocr(&run, Outcome::Cancelled, cx);
                            } else if current {
                                document.end_ocr(&run, other, read, cx);
                            } else {
                                document.finish_ocr(&run, Outcome::Changed, cx);
                            }
                        });
                        return;
                    }
                };
                // Adoption: the store commits the copy if the bytes it read are still current.
                let (candidate, outline) = candidate;
                let _ = this.update(cx, |document, cx| {
                    document.adopt_ocr_candidate(candidate, basis, outline, run, cx);
                });
                return;
            }
        })
        .detach();
        cx.notify();
        Ok(admitted)
    }

    /// Commits a finished OCR candidate through the store. If the app disk is full, waits outside
    /// `files::run` and tries again every ~5 s until space returns, another error occurs, or the
    /// job is cancelled or closed.
    pub(crate) fn adopt_ocr_candidate(
        &mut self,
        candidate: run::Candidate,
        basis: Arc<OcrBasis>,
        outline: run::Outline,
        run: Arc<Run>,
        cx: &mut Context<Self>,
    ) {
        self.ocr.status = Status::Applying;
        session::log(json!({"event": "ocr-applying"}), cx);
        let candidate_slot = Arc::new(Mutex::new(Some(candidate)));
        let initial_claimed = Arc::new(AtomicBool::new(false));
        self.ocr_adopt_pending = Some(super::PendingOcrAdopt {
            run: run.clone(),
            candidate: candidate_slot.clone(),
        });
        let task = cx.spawn(async move |this, cx| {
            let committed = loop {
                if run.cancelled() || crate::store::gate::is_closed() {
                    break Err(ocr_cancelled());
                }
                let Ok(Some(work)) = this.update(cx, |doc, cx| {
                    if doc.ocr.status != Status::Applying {
                        doc.ocr.status = Status::Applying;
                        cx.notify();
                    }
                    let Some(mut edits) = doc.edits.clone() else {
                        doc.ocr_adopt = None;
                        doc.ocr_adopt_pending = None;
                        return None;
                    };
                    edits.review = doc.review.snapshot();
                    let (revision, notes) = (doc.revision.clone(), doc.notes.clone());
                    let place =
                        doc.work_lane(basis.file_revision.is_none() && doc.directory.is_some());
                    let claimed = Arc::new(AtomicBool::new(false));
                    if let Some((slot_claimed, _)) = &mut doc.ocr_adopt {
                        *slot_claimed = claimed.clone();
                    }
                    let (basis, run_for_stop, worker_slot) =
                        (basis.clone(), run.clone(), candidate_slot.clone());
                    #[cfg(test)]
                    let test_hook = doc.ocr_adopt_hook.clone();
                    Some(files::run(place, cx.background_executor(), move || {
                        if claimed.swap(true, Ordering::AcqRel) {
                            return None;
                        }
                        let candidate = worker_slot
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take()?;
                        #[cfg(test)]
                        let ran_hook = if let Some(hook) = &test_hook {
                            (hook.lock().unwrap_or_else(PoisonError::into_inner))();
                            true
                        } else {
                            false
                        };
                        let result =
                            edits.adopt_ocr(&basis, &revision, candidate.path(), &notes, &|| {
                                run_for_stop.cancelled()
                            });
                        #[cfg(test)]
                        if ran_hook {
                            crate::store::drill::testing::clear();
                        }
                        match result {
                            Err(ref error)
                                if crate::shell::catalog::is_app_disk_full(error)
                                    && !run_for_stop.cancelled() =>
                            {
                                *worker_slot.lock().unwrap_or_else(PoisonError::into_inner) =
                                    Some(candidate);
                                None
                            }
                            Err(_) if run_for_stop.cancelled() => Some(Err(ocr_cancelled())),
                            other => Some(other),
                        }
                    }))
                }) else {
                    return;
                };
                if let Some(final_result) = work.await {
                    break final_result;
                }
                let _ = this.update(cx, |document, cx| {
                    document.ocr.status = Status::WaitingForSpace;
                    session::log(json!({"event": "ocr-waiting-for-space"}), cx);
                    cx.notify();
                });
                for _ in 0..FULL_DISK_RETRY_STEPS {
                    if run.cancelled()
                        || this.upgrade().is_none()
                        || crate::store::gate::is_closed()
                    {
                        break;
                    }
                    cx.background_executor().timer(FULL_DISK_RETRY_STEP).await;
                }
            };
            let _ = this.update(cx, |document, cx| {
                document.ocr_adopt = None;
                document.ocr_adopt_pending = None;
                match committed {
                    Ok(adopted) => document.ocr_committed(&run, adopted, outline, cx),
                    Err(error) if error.code == "cancelled" => {
                        document.finish_ocr(&run, Outcome::Cancelled, cx)
                    }
                    Err(error) if error.code == "revision" => {
                        document.finish_ocr(&run, Outcome::Changed, cx)
                    }
                    Err(error) if error.code == "file-changed" => {
                        document.finish_ocr(&run, Outcome::FileChanged, cx)
                    }
                    Err(error) => document.finish_ocr(
                        &run,
                        Outcome::Failed {
                            code: format!("adopt:{}", error.code),
                            outline: Default::default(),
                        },
                        cx,
                    ),
                }
            });
        });
        self.ocr_adopt = Some((initial_claimed, task));
        cx.notify();
    }

    /// A25 Apply: the review's word corrections become one undoable working revision. The task
    /// answers once the document holds them, or why not.
    pub fn apply_correction(
        &mut self,
        page: crate::ocr::review::Page,
        correction: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Option<futures::channel::oneshot::Receiver<Result<(), String>>> {
        if self.saving || self.correcting || self.paging || self.ocr.active() {
            return None;
        }
        let mut edits = self.edits.clone()?;
        edits.review = self.review.snapshot();
        let basis = edits.ocr_basis().ok()?;
        self.correcting = true;
        cx.notify();
        let (revision, notes) = (self.revision.clone(), self.notes.clone());
        let place = self.work_lane(basis.file_revision.is_none() && self.directory.is_some());
        let claimed = Arc::new(AtomicBool::new(false));
        let worker = claimed.clone();
        let (reply_tx, reply_rx) = futures::channel::oneshot::channel();
        let committed = files::run(place, cx.background_executor(), move || {
            if worker.swap(true, Ordering::AcqRel) {
                return Err(crate::engine::Error::new("cancelled", ""));
            }
            edits.correct_ocr(&basis, &revision, &page, &correction, &notes)
        });
        let task = cx.spawn(async move |this, cx| {
            let committed = committed.await;
            if let Ok(result) = this.update(cx, |document, cx| {
                document.correction = None;
                document.correcting = false;
                session::log(
                    json!({"event": "review-applied", "ok": committed.is_ok()}),
                    cx,
                );
                match committed {
                    Ok((adopted, review)) => {
                        document.review = review;
                        document.bytes_committed(adopted, cx);
                        Ok(())
                    }
                    Err(error) => {
                        cx.notify();
                        Err(error.code)
                    }
                }
            }) {
                let _ = reply_tx.send(result);
            }
        });
        self.correction = Some((claimed, task));
        Some(reply_rx)
    }

    /// The working bytes are a new revision a file entry undoes: every view reads them again.
    pub(crate) fn bytes_committed(
        &mut self,
        adopted: crate::pilot_edit::Adopted,
        cx: &mut Context<Self>,
    ) {
        if let Some(edits) = &mut self.edits {
            edits.ocr_adopted(adopted);
            let projection = edits.projection();
            self.adopt_projection(projection);
        }
        self.advance_generation(None);
        self.drafts.stored = None;
        self.persist_drafts(cx);
        cx.notify();
    }

    /// Stops the run before its result is committed.
    pub fn cancel_ocr(&mut self, cx: &mut Context<Self>) {
        if !self.ocr.active() {
            return;
        }
        self.ocr.cancel();
        session::log(json!({"event": "ocr-cancel-requested"}), cx);
        if super::cancel_queued(&mut self.ocr_adopt)
            && let Some(pending) = self.ocr_adopt_pending.take()
        {
            let run = pending.run.clone();
            drop(pending);
            self.finish_ocr(&run, Outcome::Cancelled, cx);
            return;
        }
        cx.notify();
    }

    /// Atomically revokes any queued OCR adoption before a confirmed close is allowed.
    /// Returns `false` if a worker already admitted the write, so the normal `Applying` block holds.
    pub fn claim_ocr_for_close(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.ocr.applying() {
            return true;
        }
        if !super::cancel_queued(&mut self.ocr_adopt) {
            return false;
        }
        self.ocr.cancel();
        if let Some(pending) = self.ocr_adopt_pending.take() {
            let run = pending.run.clone();
            drop(pending);
            self.finish_ocr(&run, Outcome::Cancelled, cx);
        }
        true
    }

    pub fn cancel_correction(&mut self, cx: &mut Context<Self>) -> bool {
        let cancelled = super::cancel_queued(&mut self.correction);
        if cancelled {
            self.correcting = false;
            cx.notify();
        }
        cancelled
    }

    pub(crate) fn ocr_committed(
        &mut self,
        run: &Arc<Run>,
        adopted: crate::pilot_edit::Adopted,
        outline: run::Outline,
        cx: &mut Context<Self>,
    ) {
        let content = |document: &Self| document.edits.as_ref().map_or(0, PilotEdit::content);
        let before = content(self);
        self.bytes_committed(adopted, cx);
        let _ = run.commit.set(Committed {
            before,
            after: content(self),
        });
        if let Some(offer) = &mut self.scan.ocr_offer {
            let revision = self.edits.as_ref().map_or(1, PilotEdit::file_revision);
            offer.cover(revision, outline.pages_with_text());
            // The errors name no page that a later run could be asked for: such a run covers none.
            // Pages where OCR found no text stay uncovered so the offer still stands for them;
            // if the diagnostic cap omitted any no-text page number, do not assume the rest covered.
            if outline.errors.is_empty() && !outline.has_unlisted_no_text() {
                let no_text = outline.no_text_page_set();
                offer.cover(
                    revision,
                    run.pages.numbers().filter(|page| !no_text.contains(page)),
                );
            }
        }
        self.finish_ocr(run, Outcome::Applied { outline }, cx);
    }

    /// Admits a run without an engine behind it.
    #[cfg(test)]
    pub(crate) fn admit_ocr_for_test(&mut self, pages: Pages) -> Arc<Run> {
        let run = Run::new(self.ocr.settings.clone(), pages, Default::default());
        self.ocr.begin(run.clone());
        run
    }

    #[cfg(test)]
    pub(crate) fn set_adopt_test_hook(&mut self, hook: impl FnMut() + Send + 'static) {
        self.ocr_adopt_hook = Some(Arc::new(Mutex::new(Box::new(hook))));
    }

    /// Ends a run that wrote nothing. `read` is the file revision it read.
    pub(crate) fn end_ocr(
        &mut self,
        run: &Arc<Run>,
        finish: Finish,
        read: u64,
        cx: &mut Context<Self>,
    ) {
        // Every page has text then. The engine names only the first 10,000.
        if let (Finish::NothingToDo(_), Some(offer)) = (&finish, &mut self.scan.ocr_offer) {
            offer.cover(read, run.pages.numbers());
        }
        let outcome = match finish {
            Finish::Cancelled => Outcome::Cancelled,
            Finish::NothingToDo(outline) => Outcome::NothingToDo { outline },
            Finish::Failed { code, outline } => Outcome::Failed { code, outline },
            Finish::Written(..) => unreachable!("a written result is adopted"),
        };
        self.finish_ocr(run, outcome, cx);
    }

    /// Whether the notice of the cleanup that made this document offers OCR.
    pub fn offers_ocr(&self) -> bool {
        self.scan
            .ocr_offer
            .as_ref()
            .is_some_and(|offer| offer.stands(self.total_pages as u32))
    }

    fn finish_ocr(&mut self, run: &Arc<Run>, outcome: Outcome, cx: &mut Context<Self>) {
        let event = match &outcome {
            Outcome::Cancelled => "cancelled".to_owned(),
            Outcome::Applied { .. } => "applied".to_owned(),
            Outcome::NothingToDo { .. } => "nothing-to-do".to_owned(),
            Outcome::Changed => "changed".to_owned(),
            Outcome::FileChanged => "file-changed".to_owned(),
            Outcome::Failed { code, outline } => {
                let detail = if outline.errors.is_empty() {
                    code.clone()
                } else {
                    format!("{code}: {}", outline.errors.join("; "))
                };
                crate::app_log::error(&format!("OCR failed: {detail}"));
                format!("failed:{code}")
            }
        };
        session::log(json!({"event": "ocr-finished", "outcome": event}), cx);
        self.ocr.end(run, outcome);
        ocr_session::models_changed(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::recent::Recent;
    use gpui::AppContext;

    #[gpui::test]
    fn start_ocr_is_blocked_while_text_review_apply_writes(cx: &mut gpui::TestAppContext) {
        let pdf = std::path::PathBuf::from("/tmp/ocr-correcting.pdf");
        let document = cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            let options = crate::viewport::Options {
                pilot: false,
                file: None,
                tile: 512,
                log: None,
                cycles: None,
                script: Vec::new(),
                pause: std::time::Duration::ZERO,
                edits: None,
                memory: None,
            };
            session::install(
                None,
                None,
                Recent::load(None, false).unwrap(),
                options,
                (800., 600.),
                cx,
            );
            cx.new(|cx| SharedDocument::new(pdf, "rev".into(), None, cx))
        });

        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.correcting = true;
                assert_eq!(
                    doc.start_ocr(Pages::All { count: 1 }, cx).err(),
                    Some("errors.ocr.disabled"),
                    "OCR must not start while a text-review Apply is writing (PR-P06)"
                );
            });
        });
    }

    #[gpui::test]
    fn shared_document_moved_remaps_and_shelves_review_drafts(cx: &mut gpui::TestAppContext) {
        use crate::history::pages::PageMap;
        use crate::ocr::{catalog, layout, review};

        let make_page = |number: u32| {
            let line = layout::Line {
                block: 0,
                text: "Same scan".into(),
                left: 10.0,
                right: 110.0,
                baseline: 200.0,
                size: 12.0,
                role: None,
                heading_level: None,
                paragraph_break: None,
                table_cell: None,
            };
            match catalog::from_evb_ocr_lines(number, &[line]) {
                catalog::Read::Page(page) => page,
                _ => panic!("expected page"),
            }
        };
        let p1 = make_page(1);
        let p2 = make_page(2);
        let pdf = std::path::PathBuf::from("/tmp/review-moved.pdf");
        let document = cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            let options = crate::viewport::Options {
                pilot: false,
                file: None,
                tile: 512,
                log: None,
                cycles: None,
                script: Vec::new(),
                pause: std::time::Duration::ZERO,
                edits: None,
                memory: None,
            };
            session::install(
                None,
                None,
                Recent::load(None, false).unwrap(),
                options,
                (800., 600.),
                cx,
            );
            cx.new(|cx| SharedDocument::new(pdf, "rev".into(), None, cx))
        });

        cx.update(|cx| {
            document.update(cx, |doc, _| {
                let mut draft = review::Draft::new(&p1);
                draft.edit(0, "Edited scan".into(), review::Choice::Auto);
                doc.review.put(&p1, draft);

                let swap = PageMap::reorder(&[1, 0]).unwrap();
                doc.moved(Some(Arc::new(swap)), Some(10));
                assert!(doc.review.correction(&p1).is_none());
                assert!(doc.review.correction(&p2).is_some());

                let delete_p2 = PageMap::delete(2, &[1]).unwrap();
                doc.moved(Some(Arc::new(delete_p2.clone())), Some(11));
                assert!(doc.review.correction(&p1).is_none());
                assert!(doc.review.correction(&p2).is_none());

                doc.moved(Some(Arc::new(delete_p2.invert())), Some(11));
                assert!(doc.review.correction(&p2).is_some());

                doc.moved(None, None);
                assert!(doc.review.correction(&p2).is_none());
                assert_eq!(doc.review.retained_unmapped_count(), 1);
            });
        });
    }

    #[gpui::test]
    fn undo_of_ocr_keeps_review_drafts_on_other_pages(cx: &mut gpui::TestAppContext) {
        use crate::history::ledger::Direction;
        use crate::ocr::{catalog, layout, review};
        use crate::pilot_edit::NoteDrafts;
        use crate::store::Store;

        let make_page = |number: u32, text: &str| {
            let line = layout::Line {
                block: 0,
                text: text.into(),
                left: 10.0,
                right: 110.0,
                baseline: 200.0,
                size: 12.0,
                role: None,
                heading_level: None,
                paragraph_break: None,
                table_cell: None,
            };
            match catalog::from_evb_ocr_lines(number, &[line]) {
                catalog::Read::Page(page) => page,
                _ => panic!("expected page"),
            }
        };
        let p1 = make_page(1, "Page one scan");
        let p2 = make_page(2, "Page two scan");
        let p3_ocr = make_page(3, "Page three OCR");
        let p3_reverted = make_page(3, "Page three raw");

        let root = crate::store::testing::scratch("undo-ocr-keeps-drafts");
        let pdf = root.join("book.pdf");
        let candidate = root.join("book-ocr.pdf");
        std::fs::write(&pdf, b"%PDF-1.7 original\n%%EOF\n").unwrap();
        std::fs::write(&candidate, b"%PDF-1.7 with-ocr-page-3\n%%EOF\n").unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let store = Store::open(&root.join("store")).unwrap();
        let edits = PilotEdit::new(pdf.clone(), Some(store));

        let document = cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            let options = crate::viewport::Options {
                pilot: false,
                file: None,
                tile: 512,
                log: None,
                cycles: None,
                script: Vec::new(),
                pause: std::time::Duration::ZERO,
                edits: None,
                memory: None,
            };
            session::install(
                None,
                None,
                Recent::load(None, false).unwrap(),
                options,
                (800., 600.),
                cx,
            );
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
        });

        // Put drafts on pages 1 and 2, adopt OCR on page 3, then Undo the OCR file entry.
        let adopted = cx.update(|cx| {
            let edits = document.read(cx).edits.clone().expect("edits");
            let basis = edits.ocr_basis().expect("ocr basis");
            assert!(edits.ocr_holds(&basis));
            edits
                .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
                .expect("adopt ocr")
        });

        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                let mut d1 = review::Draft::new(&p1);
                d1.edit(0, "Page one edited".into(), review::Choice::Auto);
                doc.review.put(&p1, d1);

                let mut d2 = review::Draft::new(&p2);
                d2.edit(0, "Page two edited".into(), review::Choice::Auto);
                doc.review.put(&p2, d2);

                let mut d3 = review::Draft::new(&p3_ocr);
                d3.edit(0, "Page three edited".into(), review::Choice::Auto);
                doc.review.put(&p3_ocr, d3);

                doc.bytes_committed(adopted, cx);
                assert!(doc.review.correction(&p1).is_some());
                assert!(doc.review.correction(&p2).is_some());

                let mut edits = doc.edits.clone().expect("edits");
                assert!(
                    edits.step(Direction::Undo, false).expect("undo ocr"),
                    "OCR file entry must undo"
                );
                assert!(edits.same_page_order());
                doc.set_edits("tab-1", edits, cx);

                assert!(
                    doc.review.correction(&p1).is_some(),
                    "Undo of OCR on page 3 must keep page 1 review draft"
                );
                assert!(
                    doc.review.correction(&p2).is_some(),
                    "Undo of OCR on page 3 must keep page 2 review draft"
                );
                assert_eq!(
                    doc.review.retained_unmapped_count(),
                    0,
                    "Undo of OCR must not move drafts to unmapped"
                );
                assert!(
                    doc.review.correction(&p3_reverted).is_none(),
                    "reverted page 3 text must not match the OCR draft"
                );
            });
        });

        let _ = std::fs::remove_dir_all(root);
    }

    /// A11.03 and A18.01: a verdict speaks of the bytes the run read, and a commit names its own change.
    #[gpui::test]
    fn an_ocr_run_knows_its_bytes_and_its_own_commit(cx: &mut gpui::TestAppContext) {
        use crate::{
            pilot_edit::{NoteDrafts, PilotEdit},
            store::Store,
        };
        let root = crate::store::testing::scratch("ocr-run-receipt");
        let pdf = root.join("book.pdf");
        let candidate = root.join("book-ocr.pdf");
        std::fs::write(&pdf, b"%PDF-1.7 original\n%%EOF\n").unwrap();
        std::fs::write(&candidate, b"%PDF-1.7 with-text\n%%EOF\n").unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let edits = PilotEdit::new(pdf.clone(), Some(Store::open(&root.join("store")).unwrap()));
        let document = cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            let options = crate::viewport::Options {
                pilot: false,
                file: None,
                tile: 512,
                log: None,
                cycles: None,
                script: Vec::new(),
                pause: std::time::Duration::ZERO,
                edits: None,
                memory: None,
            };
            let recent = Recent::load(None, false).unwrap();
            session::install(None, None, recent, options, (800., 600.), cx);
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
        });
        let edits = cx.update(|cx| document.read(cx).edits.clone().unwrap());

        let basis = edits.ocr_basis().unwrap();
        assert!(edits.ocr_holds(&basis));
        std::fs::write(&pdf, b"%PDF-1.7 replaced by another program\n%%EOF\n").unwrap();
        assert!(!edits.ocr_holds(&basis), "the file is another one now");
        std::fs::write(&pdf, b"%PDF-1.7 original\n%%EOF\n").unwrap();

        let basis = edits.ocr_basis().unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let adopted = edits
            .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
            .unwrap();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
                let before = doc.edits.as_ref().unwrap().content();
                doc.ocr_committed(&run, adopted, run::Outline::default(), cx);
                let edits = doc.edits.as_ref().unwrap();
                let after = edits.content();
                assert_ne!(before, after);
                assert_eq!(run.commit.get(), Some(&Committed { before, after }));
                assert!(!edits.ocr_holds(&basis), "the document moved on");
                assert!(matches!(run.outcome(), Some(Outcome::Applied { .. })));
            });
        });
        let _ = std::fs::remove_dir_all(root);
    }

    /// Both readings read the same bytes, so only the run tells them apart.
    #[gpui::test]
    fn a_late_result_of_an_older_reading_does_not_end_the_newer_one(cx: &mut gpui::TestAppContext) {
        let (root, document) = cleaned("late-older-reading", cx);
        cx.update(|cx| {
            document.update(cx, |document, cx| {
                let older = document.admit_ocr_for_test(Pages::Ranges(vec![(1, 1)]));
                let newer = document.admit_ocr_for_test(Pages::Ranges(vec![(2, 2)]));
                let nothing = || Finish::NothingToDo(run::Outline::default());
                document.end_ocr(&older, nothing(), 1, cx);
                assert!(matches!(older.outcome(), Some(Outcome::NothingToDo { .. })));
                assert!(newer.outcome().is_none(), "the newer reading goes on");
                assert!(document.ocr.active());
                document.end_ocr(&newer, nothing(), 1, cx);
                assert!(newer.outcome().is_some());
                assert!(!document.ocr.active());
            })
        });
        let _ = std::fs::remove_dir_all(root);
    }

    /// A cleanup's two-page output in a real store, whose notice offers OCR.
    fn cleaned(
        name: &str,
        cx: &mut gpui::TestAppContext,
    ) -> (std::path::PathBuf, gpui::Entity<SharedDocument>) {
        let root = crate::store::testing::scratch(name);
        let pdf = root.join("cleaned.pdf");
        std::fs::write(&pdf, b"%PDF-1.7 cleaned\n%%EOF\n").unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let store = crate::store::Store::open(&root.join("store")).unwrap();
        let edits = PilotEdit::new(pdf.clone(), Some(store));
        let document = cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            let options = crate::viewport::Options {
                pilot: false,
                file: None,
                tile: 512,
                log: None,
                cycles: None,
                script: Vec::new(),
                pause: std::time::Duration::ZERO,
                edits: None,
                memory: None,
            };
            session::install(
                None,
                None,
                Recent::load(None, false).unwrap(),
                options,
                (800., 600.),
                cx,
            );
            cx.new(|cx| {
                let mut document = SharedDocument::new(pdf, revision, Some(edits), cx);
                document.set_total_pages(2);
                document.scan.ocr_offer = Some(crate::scan::review::OcrOffer::new(1));
                document
            })
        });
        (root, document)
    }

    #[gpui::test]
    fn undo_of_ocr_brings_back_the_offer_for_its_pages(cx: &mut gpui::TestAppContext) {
        use crate::history::ledger::Direction;
        let (root, document) = cleaned("undo-ocr-offer", cx);
        let candidate = root.join("recognized.pdf");
        let recognize = |page: u32, cx: &mut gpui::TestAppContext| {
            std::fs::write(&candidate, format!("%PDF-1.7 page {page}\n%%EOF\n")).unwrap();
            cx.update(|cx| {
                document.update(cx, |document, cx| {
                    let edits = document.edits.clone().unwrap();
                    let basis = edits.ocr_basis().unwrap();
                    let adopted = edits
                        .adopt_ocr(
                            &basis,
                            &document.revision,
                            &candidate,
                            &Default::default(),
                            &|| false,
                        )
                        .unwrap();
                    let pages = Pages::Ranges(vec![(page, page)]);
                    let run = document.admit_ocr_for_test(pages);
                    document.ocr_committed(&run, adopted, Default::default(), cx);
                    document.offers_ocr()
                })
            })
        };
        let step = |direction: Direction, cx: &mut gpui::TestAppContext| {
            cx.update(|cx| {
                document.update(cx, |document, cx| {
                    let mut edits = document.edits.clone().unwrap();
                    assert!(edits.step(direction, false).unwrap());
                    document.set_edits("tab-1", edits, cx);
                    document.offers_ocr()
                })
            })
        };
        assert!(recognize(1, cx), "page 2 is left");
        assert!(step(Direction::Undo, cx));
        assert!(recognize(2, cx), "the Undo took the text of page 1 away");
        assert!(!recognize(1, cx), "both pages have text");
        assert!(step(Direction::Undo, cx), "page 1 has none again");
        assert!(!step(Direction::Redo, cx), "the Redo brought it back");
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    fn a_run_with_nothing_to_do_covers_the_pages_it_was_asked_for(cx: &mut gpui::TestAppContext) {
        let (root, document) = cleaned("nothing-to-do-offer", cx);
        // Of a long document the engine names only the first pages that have text.
        let nothing_to_do = |pages: Pages, read: u64| {
            let outline = run::Outline {
                diagnostics: vec![run::Diagnostic {
                    code: "OCR_EXISTING_TEXT_SKIPPED".into(),
                    info: true,
                    page: Some(1),
                }],
                omitted: 1,
                ..Default::default()
            };
            cx.update(|cx| {
                document.update(cx, |document, cx| {
                    let run = document.admit_ocr_for_test(pages);
                    document.end_ocr(&run, Finish::NothingToDo(outline), read, cx);
                    document.offers_ocr()
                })
            })
        };
        let first = Pages::Ranges(vec![(1, 1)]);
        assert!(nothing_to_do(first, 1), "page 2 is left");
        assert!(
            nothing_to_do(Pages::All { count: 2 }, 7),
            "the run read other bytes than the document has now"
        );
        assert!(!nothing_to_do(Pages::All { count: 2 }, 1));
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    fn pages_without_recognized_text_keep_the_scan_cleanup_ocr_offer_open(
        cx: &mut gpui::TestAppContext,
    ) {
        let (root, document) = cleaned("no-text-keeps-ocr-offer", cx);
        let candidate = root.join("recognized.pdf");
        let commit =
            |pages: Pages, outline: run::Outline, tag: &str, cx: &mut gpui::TestAppContext| {
                std::fs::write(&candidate, format!("%PDF-1.7 {tag}\n%%EOF\n")).unwrap();
                cx.update(|cx| {
                    document.update(cx, |document, cx| {
                        let edits = document.edits.clone().unwrap();
                        let basis = edits.ocr_basis().unwrap();
                        let adopted = edits
                            .adopt_ocr(
                                &basis,
                                &document.revision,
                                &candidate,
                                &Default::default(),
                                &|| false,
                            )
                            .unwrap();
                        let run = document.admit_ocr_for_test(pages);
                        document.ocr_committed(&run, adopted, outline, cx);
                        document.offers_ocr()
                    })
                })
            };
        // OCR ran on both pages, but page 2 stayed without text: the offer must still stand.
        let outline_with_missing = run::Outline {
            diagnostics: vec![run::Diagnostic {
                code: "OCR_NO_TEXT_RECOGNIZED".into(),
                info: false,
                page: Some(2),
            }],
            no_text_count: 1,
            ..Default::default()
        };
        assert!(
            commit(Pages::All { count: 2 }, outline_with_missing, "pass-1", cx),
            "a page with OCR_NO_TEXT_RECOGNIZED must not count as covered"
        );
        // Even if the diagnostic list was capped and omitted the page number, the uncapped
        // no_text_count still keeps the offer open.
        let outline_with_capped_missing = run::Outline {
            no_text_count: 1,
            omitted: 1,
            ..Default::default()
        };
        assert!(
            commit(
                Pages::Ranges(vec![(2, 2)]),
                outline_with_capped_missing,
                "pass-2",
                cx
            ),
            "an uncapped no_text_count with omitted diagnostic must keep the offer open"
        );
        // Once page 2 is recognized with no missing-text count, the offer closes.
        assert!(
            !commit(
                Pages::Ranges(vec![(2, 2)]),
                run::Outline::default(),
                "pass-3",
                cx
            ),
            "covering the remaining page closes the offer"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
