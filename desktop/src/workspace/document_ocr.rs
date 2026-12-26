//! The document's OCR run (M20, section 11.1 items 4 and 5). It belongs to the shared document, so
//! it goes on while its tab is in the background and every view shows it. Its validated result is
//! committed once, through the store, on a worker that holds the document's directory as a Save
//! does; a Save of the document waits while it applies.
use super::{SharedDocument, session};
use crate::{
    jobs,
    ocr::{
        chooser::Pages,
        run::{self, Event, Finish, Request},
        session::{self as ocr_session, KeptOcr, Outcome, Run, Status},
    },
    pilot_edit::{Committed, OcrBasis, PilotEdit},
};
use futures::StreamExt;
use gpui::Context;
use serde_json::json;
use std::sync::Arc;

impl SharedDocument {
    /// Starts OCR of `pages` with the document's chosen settings. Returns the run, or the error
    /// key on refusal.
    pub fn start_ocr(
        &mut self,
        pages: Pages,
        cx: &mut Context<Self>,
    ) -> Result<Arc<Run>, &'static str> {
        if self.ocr.active() || self.ocr.has_kept() {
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
        let start_generation = self.generation;
        let start_bytes_version = edits.bytes();
        let start_protected = self.protected;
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
        });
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
                    document.adopt_ocr_written(
                        run.clone(),
                        basis.clone(),
                        Arc::new(candidate),
                        outline,
                        start_generation,
                        start_bytes_version,
                        start_protected,
                        handle.clone(),
                        cx,
                    );
                });
                return;
            }
        })
        .detach();
        cx.notify();
        Ok(admitted)
    }

    /// Adopts a validated OCR `candidate` into the app store. If the store refuses it for a
    /// storage reason, keeps the existing `Candidate` scratch holder on `self.ocr.kept` so the
    /// user can retry after freeing space without running the OCR engine again.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn adopt_ocr_written(
        &mut self,
        run: Arc<Run>,
        basis: Arc<OcrBasis>,
        candidate: Arc<run::Candidate>,
        outline: run::Outline,
        start_generation: u64,
        start_bytes_version: u64,
        start_protected: bool,
        stopped: run::Handle,
        cx: &mut Context<Self>,
    ) {
        let Some(edits) = self.edits.clone() else {
            return;
        };
        if self.generation != start_generation
            || self.protected != start_protected
            || edits.bytes() != start_bytes_version
            || edits.file_revision() != basis.revision()
        {
            self.finish_ocr(&run, Outcome::Changed, cx);
            return;
        }
        self.ocr.status = Status::Applying;
        session::log(json!({"event": "ocr-applying"}), cx);
        cx.notify();
        let revision = self.revision.clone();
        let notes = self.notes.clone();
        let store_root = edits.store_root();
        let candidate_for_task = Arc::clone(&candidate);
        let basis_for_task = Arc::clone(&basis);
        let revision_for_task = revision.clone();
        cx.spawn(async move |this, cx| {
            let committed = cx
                .background_executor()
                .spawn(async move {
                    edits.adopt_ocr(
                        &basis_for_task,
                        &revision_for_task,
                        candidate_for_task.path(),
                        &notes,
                        &|| stopped.cancelled(),
                    )
                })
                .await;
            let _ = this.update(cx, |document, cx| match committed {
                Ok(adopted) => {
                    document.ocr_committed(&run, adopted, outline, cx);
                    drop(candidate);
                }
                Err(error) if error.code == "cancelled" => {
                    document.finish_ocr(&run, Outcome::Cancelled, cx);
                }
                Err(error) if error.code == "revision" => {
                    document.finish_ocr(&run, Outcome::Changed, cx);
                }
                Err(error) if crate::pilot_edit::is_storage_refusal(&error) => {
                    let size_bytes = std::fs::metadata(candidate.path())
                        .ok()
                        .map(|meta| meta.len())
                        .filter(|&len| len > 0);
                    let folder = ocr_storage_folder(&error, store_root.as_deref(), cx);
                    let uncertain = matches!(
                        error.user_reason,
                        Some(crate::engine::UserReason::ChangeUncertain)
                    );
                    let kept = KeptOcr {
                        candidate,
                        basis,
                        outline,
                        revision,
                        generation: start_generation,
                        bytes_version: start_bytes_version,
                        protected: start_protected,
                        size_bytes,
                        folder,
                        uncertain,
                        run,
                        job_id: (1u64 << 63) | jobs::Stop::default().run(),
                    };
                    session::log(
                        json!({
                            "event": "ocr-kept",
                            "code": error.code,
                            "uncertain": uncertain,
                        }),
                        cx,
                    );
                    document.ocr.hold_kept(kept);
                    ocr_session::models_changed(cx);
                    cx.notify();
                }
                Err(error) => document.finish_ocr(
                    &run,
                    Outcome::Failed {
                        code: format!("adopt:{}", error.code),
                        outline: Default::default(),
                    },
                    cx,
                ),
            });
        })
        .detach();
    }

    /// Retries applying a kept validated OCR PDF without running the OCR engine again, after
    /// re-checking the live document's generation, protection, byte revision, and drafts.
    pub fn retry_kept_ocr(&mut self, cx: &mut Context<Self>) {
        if !crate::application::update::accepting(cx) {
            return;
        }
        if self.ocr.retrying_kept
            || self.ocr.active()
            || self.saving
            || self.paging
            || self.correcting
        {
            return;
        }
        let Some(kept) = self.ocr.kept.as_ref() else {
            return;
        };
        let Some(edits) = self.edits.clone() else {
            let kept = self.ocr.kept.take().expect("checked");
            self.finish_ocr(&kept.run, Outcome::Changed, cx);
            return;
        };
        if self.generation != kept.generation
            || self.protected != kept.protected
            || edits.bytes() != kept.bytes_version
            || edits.file_revision() != kept.basis.revision()
        {
            let kept = self.ocr.kept.take().expect("checked");
            self.finish_ocr(&kept.run, Outcome::Changed, cx);
            return;
        }
        let candidate = Arc::clone(&kept.candidate);
        let basis = Arc::clone(&kept.basis);
        let run = Arc::clone(&kept.run);
        let outline = kept.outline.clone();
        let revision = self.revision.clone();
        let notes = self.notes.clone();
        let store_root = edits.store_root();
        self.ocr.retrying_kept = true;
        self.ocr.status = Status::Applying;
        session::log(json!({"event": "ocr-kept-retry-started"}), cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let committed = cx
                .background_executor()
                .spawn(async move {
                    edits.adopt_ocr(&basis, &revision, candidate.path(), &notes, &|| false)
                })
                .await;
            let _ = this.update(cx, |document, cx| {
                if !document.ocr.retrying_kept {
                    return;
                }
                document.ocr.retrying_kept = false;
                match committed {
                    Ok(adopted) => {
                        let kept = document.ocr.kept.take();
                        document.ocr_committed(&run, adopted, outline, cx);
                        drop(kept);
                    }
                    Err(error) if error.code == "revision" => {
                        document.ocr.kept = None;
                        document.finish_ocr(&run, Outcome::Changed, cx);
                    }
                    Err(error) if crate::pilot_edit::is_storage_refusal(&error) => {
                        let folder = ocr_storage_folder(&error, store_root.as_deref(), cx);
                        let uncertain = matches!(
                            error.user_reason,
                            Some(crate::engine::UserReason::ChangeUncertain)
                        );
                        if let Some(kept) = document.ocr.kept.as_mut() {
                            kept.folder = folder.clone();
                            kept.uncertain = uncertain;
                            kept.size_bytes = std::fs::metadata(kept.candidate.path())
                                .ok()
                                .map(|meta| meta.len())
                                .filter(|&len| len > 0)
                                .or(kept.size_bytes);
                            let outcome = Outcome::Kept {
                                folder,
                                size_bytes: kept.size_bytes,
                                uncertain,
                                outline: kept.outline.clone(),
                            };
                            document.ocr.status = Status::Finished(outcome);
                            document.ocr.unseen = true;
                            document.ocr.generation += 1;
                        }
                        session::log(
                            json!({
                                "event": "ocr-kept-retry-failed",
                                "code": error.code,
                                "uncertain": uncertain,
                            }),
                            cx,
                        );
                        cx.notify();
                    }
                    Err(error) => {
                        document.ocr.kept = None;
                        document.finish_ocr(
                            &run,
                            Outcome::Failed {
                                code: format!("adopt:{}", error.code),
                                outline: Default::default(),
                            },
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Discards the kept OCR PDF, releasing its scratch holder and leaving the document unchanged.
    pub fn discard_kept_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.retrying_kept {
            return;
        }
        if let Some(kept) = self.ocr.kept.take() {
            session::log(json!({"event": "ocr-kept-discarded"}), cx);
            self.finish_ocr(&kept.run, Outcome::Cancelled, cx);
        }
    }

    /// A25 Apply: the review's word corrections become one undoable working revision. The task
    /// answers once the document holds them, or why not.
    pub fn apply_correction(
        &mut self,
        correction: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<Result<(), String>>> {
        if self.saving || self.correcting || self.paging || self.ocr.active() {
            return None;
        }
        let edits = self.edits.clone()?;
        let basis = edits.ocr_basis().ok()?;
        self.correcting = true;
        cx.notify();
        let revision = self.revision.clone();
        let notes = self.notes.clone();
        let committed = cx
            .background_executor()
            .spawn(async move { edits.correct_ocr(&basis, &revision, &correction, &notes) });
        Some(cx.spawn(async move |this, cx| {
            let committed = committed.await;
            this.update(cx, |document, cx| {
                document.correcting = false;
                session::log(
                    json!({"event": "review-applied", "ok": committed.is_ok()}),
                    cx,
                );
                match committed {
                    Ok(adopted) => {
                        document.bytes_committed(adopted, cx);
                        Ok(())
                    }
                    Err(error) => {
                        cx.notify();
                        Err(error.code)
                    }
                }
            })
            .unwrap_or_else(|_| Err("closed".into()))
        }))
    }

    /// The working bytes are a new revision a file entry undoes: every view reads them again.
    pub(super) fn bytes_committed(
        &mut self,
        adopted: crate::pilot_edit::Adopted,
        cx: &mut Context<Self>,
    ) {
        if let Some(edits) = &mut self.edits {
            edits.ocr_adopted(adopted);
            self.working = edits.working().map(Arc::new);
        }
        self.advance_generation(None);
        self.drafts.stored = None;
        self.persist_drafts(cx);
        cx.notify();
    }

    /// Stops the run before its result is committed.
    pub fn cancel_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.active() {
            self.ocr.cancel();
            session::log(json!({"event": "ocr-cancel-requested"}), cx);
            cx.notify();
        }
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
            if outline.errors.is_empty() {
                offer.cover(revision, run.pages.numbers());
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
            Outcome::Kept { .. } => "kept".to_owned(),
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

fn ocr_storage_folder(
    error: &crate::engine::Error,
    store_root: Option<&std::path::Path>,
    cx: &gpui::App,
) -> std::path::PathBuf {
    if let Some(crate::engine::UserReason::AppDiskFull(folder)) = &error.user_reason {
        return folder.clone();
    }
    store_root
        .map(std::path::Path::to_path_buf)
        .or_else(|| {
            cx.global::<session::Session>()
                .store
                .as_ref()
                .map(|store| store.root().to_path_buf())
        })
        .unwrap_or_default()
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

    fn kept_ocr_fixture(
        name: &str,
        cx: &mut gpui::TestAppContext,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        Vec<u8>,
        gpui::Entity<SharedDocument>,
    ) {
        let root = crate::store::testing::scratch(name);
        let pdf = root.join("scan.pdf");
        let original_bytes = crate::whiteboard::build_blank_pdf(1);
        std::fs::write(&pdf, &original_bytes).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let store = crate::store::Store::open(&root.join("store")).unwrap();
        let edits = PilotEdit::new(pdf.clone(), Some(store.clone()));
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
                Some(root.clone()),
                Some(store),
                Recent::load(None, false).unwrap(),
                options,
                (800., 600.),
                cx,
            );
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision, Some(edits), cx))
        });
        (root, pdf, original_bytes, document)
    }

    /// Proves OCR adoption refusal at revision copy, file sync, and manifest write keeps the
    /// existing `Candidate` scratch holder intact, refuses overlapping runs, retries without
    /// re-running the OCR engine, and adds exactly one undoable history entry.
    #[gpui::test]
    fn ocr_refusal_at_copy_sync_and_manifest_write_keeps_candidate_and_retries_once(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::ledger::Direction;
        use crate::store::drill::testing as hooks;

        for (index, (point, kind)) in [
            ("revision-copy", std::io::ErrorKind::StorageFull),
            ("revision-file-sync", std::io::ErrorKind::StorageFull),
            ("manifest-temp-written", std::io::ErrorKind::StorageFull),
            ("revision-file-sync", std::io::ErrorKind::Other),
        ]
        .into_iter()
        .enumerate()
        {
            let (root, pdf, original_bytes, document) =
                kept_ocr_fixture(&format!("ocr-kept-point-{index}"), cx);
            let scratch_root = root.join("job-scratch");
            let mut ocr_bytes = crate::whiteboard::build_blank_pdf(1);
            ocr_bytes.extend_from_slice(format!("\n%ocr-result-{index}\n").as_bytes());
            let output = jobs::Output::for_test(&scratch_root);
            std::fs::write(&output.path, &ocr_bytes).unwrap();
            let candidate_path = output.path.clone();
            let candidate_dir = candidate_path.parent().unwrap().to_path_buf();
            let candidate = Arc::new(run::Candidate { output });

            let (run, basis, start_gen, start_bytes, start_prot) = cx.update(|cx| {
                document.update(cx, |doc, _| {
                    let edits = doc.edits.as_ref().unwrap();
                    let basis = Arc::new(edits.ocr_basis().unwrap());
                    let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
                    (run, basis, doc.generation, edits.bytes(), doc.protected)
                })
            });

            hooks::on(point, move || Err(std::io::Error::from(kind)));
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.adopt_ocr_written(
                        run.clone(),
                        basis.clone(),
                        candidate.clone(),
                        run::Outline::default(),
                        start_gen,
                        start_bytes,
                        start_prot,
                        Default::default(),
                        cx,
                    );
                });
            });
            drop(candidate);
            cx.run_until_parked();
            hooks::clear();

            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    assert!(
                        doc.ocr.has_kept(),
                        "OCR result must stay kept after refusal at {point} ({kind:?})"
                    );
                    assert!(
                        matches!(doc.ocr.status, Status::Finished(Outcome::Kept { .. })),
                        "OCR status must reflect Kept at {point}"
                    );
                    assert!(
                        run.outcome().is_none(),
                        "kept result must not prematurely finalize run.outcome"
                    );
                    assert_eq!(std::fs::read(&candidate_path).unwrap(), ocr_bytes);
                    assert_eq!(std::fs::read(&pdf).unwrap(), original_bytes);
                    assert_eq!(
                        doc.start_ocr(Pages::All { count: 1 }, cx).err(),
                        Some("errors.ocr.alreadyRunning"),
                        "a second OCR run must not overwrite a kept result"
                    );
                    assert!(doc.runs_a_job());
                    assert_eq!(doc.running_jobs().len(), 1);
                });
            });

            // Retry after freeing space: commits without running the engine again, adds exactly
            // one undoable history entry, and releases candidate scratch only after acceptance.
            cx.update(|cx| {
                document.update(cx, |doc, cx| doc.retry_kept_ocr(cx));
            });
            cx.run_until_parked();

            cx.update(|cx| {
                document.update(cx, |doc, _| {
                    assert!(!doc.ocr.has_kept());
                    assert!(matches!(run.outcome(), Some(Outcome::Applied { .. })));
                    let working = doc.working.as_ref().expect("working revision");
                    assert_eq!(std::fs::read(&working.path).unwrap(), ocr_bytes);
                    let mut edits = doc.edits.clone().unwrap();
                    assert!(edits.can_undo(), "applied OCR must create a history entry");
                    assert!(edits.step(Direction::Undo, false).unwrap());
                    assert!(
                        !edits.can_undo(),
                        "retry must create exactly one history entry, not two"
                    );
                });
            });
            assert!(
                !candidate_dir.exists(),
                "candidate scratch must be cleaned once adopted"
            );
            assert_eq!(std::fs::read(&pdf).unwrap(), original_bytes);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// Proves an uncertain manifest during OCR adoption is reconciled before Retry: when the old
    /// manifest returns, Retry commits once; when the new manifest already landed, Retry adopts it
    /// without mutating a second time (still one history entry).
    #[gpui::test]
    fn ocr_uncertain_manifest_reconciles_before_retry_with_single_history_entry(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::ledger::Direction;
        use crate::store::drill::testing as hooks;

        for landed in [false, true] {
            let (root, pdf, original_bytes, document) =
                kept_ocr_fixture(&format!("ocr-uncertain-{landed}"), cx);
            // Materialize the store directory first so the OCR commit is a `mutate` (not `create`).
            let manifest_path = cx.update(|cx| {
                document.update(cx, |doc, _| {
                    let edits = doc.edits.as_ref().unwrap();
                    let _ = edits.store_drafts(&Default::default(), &doc.revision);
                    let id = edits.projection().directory.expect("store dir id");
                    root.join("store")
                        .join("documents")
                        .join(id)
                        .join("manifest.json")
                })
            });
            assert!(manifest_path.exists());

            let scratch_root = root.join("job-scratch");
            let mut ocr_bytes = crate::whiteboard::build_blank_pdf(1);
            ocr_bytes.extend_from_slice(format!("\n%ocr-uncertain-{landed}\n").as_bytes());
            let output = jobs::Output::for_test(&scratch_root);
            std::fs::write(&output.path, &ocr_bytes).unwrap();
            let candidate_path = output.path.clone();
            let candidate = Arc::new(run::Candidate { output });

            let (run, basis, start_gen, start_bytes, start_prot) = cx.update(|cx| {
                document.update(cx, |doc, _| {
                    let edits = doc.edits.as_ref().unwrap();
                    let basis = Arc::new(edits.ocr_basis().unwrap());
                    let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
                    (run, basis, doc.generation, edits.bytes(), doc.protected)
                })
            });

            let restore_manifest = hooks::lose_change(manifest_path.clone(), landed);
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.adopt_ocr_written(
                        run.clone(),
                        basis.clone(),
                        candidate.clone(),
                        run::Outline::default(),
                        start_gen,
                        start_bytes,
                        start_prot,
                        Default::default(),
                        cx,
                    );
                });
            });
            drop(candidate);
            cx.run_until_parked();
            hooks::clear();

            cx.read_with(&document, |doc, _| {
                assert!(doc.ocr.has_kept(), "uncertain commit must keep OCR result");
                assert!(
                    matches!(
                        doc.ocr.status,
                        Status::Finished(Outcome::Kept {
                            uncertain: true,
                            ..
                        })
                    ),
                    "kept status must note uncertain manifest"
                );
                assert!(candidate_path.exists());
            });

            // While manifest is still unreadable, Retry stays uncertain and keeps the result.
            cx.update(|cx| {
                document.update(cx, |doc, cx| doc.retry_kept_ocr(cx));
            });
            cx.run_until_parked();
            cx.read_with(&document, |doc, _| {
                assert!(doc.ocr.has_kept(), "unreadable manifest must keep result");
            });

            // Restore the disk manifest (either prior or landed) and retry.
            restore_manifest();
            cx.update(|cx| {
                document.update(cx, |doc, cx| doc.retry_kept_ocr(cx));
            });
            cx.run_until_parked();

            cx.update(|cx| {
                document.update(cx, |doc, _| {
                    assert!(!doc.ocr.has_kept());
                    assert!(matches!(run.outcome(), Some(Outcome::Applied { .. })));
                    let working = doc.working.as_ref().expect("working revision");
                    assert_eq!(std::fs::read(&working.path).unwrap(), ocr_bytes);
                    let mut edits = doc.edits.clone().unwrap();
                    assert!(edits.can_undo());
                    assert!(edits.step(Direction::Undo, false).unwrap());
                    assert!(
                        !edits.can_undo(),
                        "reconciled retry (landed={landed}) must leave exactly one history entry"
                    );
                });
            });
            assert!(!candidate_path.exists());
            assert_eq!(std::fs::read(&pdf).unwrap(), original_bytes);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// Proves Retry checks the live document again (generation, protection, file revision) and
    /// refuses to apply a stale OCR result when the document changed meanwhile.
    #[gpui::test]
    fn ocr_kept_retry_refuses_when_document_changed_meanwhile(cx: &mut gpui::TestAppContext) {
        use crate::store::drill::testing as hooks;

        for reason in ["generation", "protection", "file-replaced"] {
            let (root, pdf, _, document) =
                kept_ocr_fixture(&format!("ocr-kept-changed-{reason}"), cx);
            let scratch_root = root.join("job-scratch");
            let mut ocr_bytes = crate::whiteboard::build_blank_pdf(1);
            ocr_bytes.extend_from_slice(b"\n%stale-ocr\n");
            let output = jobs::Output::for_test(&scratch_root);
            std::fs::write(&output.path, &ocr_bytes).unwrap();
            let candidate_path = output.path.clone();
            let candidate = Arc::new(run::Candidate { output });

            let (run, basis, start_gen, start_bytes, start_prot) = cx.update(|cx| {
                document.update(cx, |doc, _| {
                    let edits = doc.edits.as_ref().unwrap();
                    let basis = Arc::new(edits.ocr_basis().unwrap());
                    let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
                    (run, basis, doc.generation, edits.bytes(), doc.protected)
                })
            });

            hooks::on("revision-copy", || {
                Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
            });
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.adopt_ocr_written(
                        run.clone(),
                        basis.clone(),
                        candidate.clone(),
                        run::Outline::default(),
                        start_gen,
                        start_bytes,
                        start_prot,
                        Default::default(),
                        cx,
                    );
                });
            });
            drop(candidate);
            cx.run_until_parked();
            hooks::clear();
            assert!(cx.read(|cx| document.read(cx).ocr.has_kept()));

            match reason {
                "generation" => cx.update(|cx| {
                    document.update(cx, |doc, _| doc.advance_generation(None));
                }),
                "protection" => cx.update(|cx| {
                    document.update(cx, |doc, _| doc.protected = !doc.protected);
                }),
                "file-replaced" => {
                    std::fs::write(&pdf, b"%PDF-1.7 replaced-while-waiting\n%%EOF\n").unwrap();
                }
                _ => unreachable!(),
            }

            cx.update(|cx| {
                document.update(cx, |doc, cx| doc.retry_kept_ocr(cx));
            });
            cx.run_until_parked();

            cx.read_with(&document, |doc, _| {
                assert!(!doc.ocr.has_kept());
                assert_eq!(doc.ocr.status, Status::Finished(Outcome::Changed));
                assert_eq!(run.outcome(), Some(&Outcome::Changed));
                assert!(
                    !doc.edits.as_ref().unwrap().can_undo(),
                    "stale OCR result must not be applied after {reason}"
                );
            });
            assert!(!candidate_path.exists());
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// Proves live annotation drafts added while a kept OCR result waits are preserved and rebound
    /// onto the new OCR revision on Retry, with OCR adding a single undoable file entry.
    #[gpui::test]
    fn ocr_kept_retry_preserves_live_annotation_drafts(cx: &mut gpui::TestAppContext) {
        use crate::history::annotations::Kind;
        use crate::history::ledger::Direction;
        use crate::store::drill::testing as hooks;

        let (root, _pdf, _, document) = kept_ocr_fixture("ocr-kept-live-drafts", cx);
        let scratch_root = root.join("job-scratch");
        let mut ocr_bytes = crate::whiteboard::build_blank_pdf(1);
        ocr_bytes.extend_from_slice(b"\n%ocr-with-drafts\n");
        let output = jobs::Output::for_test(&scratch_root);
        std::fs::write(&output.path, &ocr_bytes).unwrap();
        let candidate = Arc::new(run::Candidate { output });

        let (run, basis, start_gen, start_bytes, start_prot) = cx.update(|cx| {
            document.update(cx, |doc, _| {
                let edits = doc.edits.as_ref().unwrap();
                let basis = Arc::new(edits.ocr_basis().unwrap());
                let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
                (run, basis, doc.generation, edits.bytes(), doc.protected)
            })
        });

        hooks::on("revision-copy", || {
            Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
        });
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.adopt_ocr_written(
                    run.clone(),
                    basis.clone(),
                    candidate.clone(),
                    run::Outline::default(),
                    start_gen,
                    start_bytes,
                    start_prot,
                    Default::default(),
                    cx,
                );
            });
        });
        drop(candidate);
        cx.run_until_parked();
        hooks::clear();
        assert!(cx.read(|cx| document.read(cx).ocr.has_kept()));

        // User adds an annotation draft while the kept OCR result waits for free disk space.
        let added_id = cx.update(|cx| {
            document.update(cx, |doc, _| {
                let edits = doc.edits.as_mut().unwrap();
                edits
                    .create(
                        Kind::Shape,
                        0,
                        json!({
                            "tool": "rectangle",
                            "rect": {"left": 0.1, "top": 0.1, "width": 0.3, "height": 0.2},
                            "points": [{"x": 0.1, "y": 0.1}, {"x": 0.4, "y": 0.3}],
                            "strokeColor": "#2563eb",
                            "strokeWidth": 2,
                            "fill": null,
                            "opacity": 1
                        }),
                    )
                    .unwrap()
            })
        });

        cx.update(|cx| {
            document.update(cx, |doc, cx| doc.retry_kept_ocr(cx));
        });
        cx.run_until_parked();

        cx.update(|cx| {
            document.update(cx, |doc, _| {
                assert!(!doc.ocr.has_kept());
                assert!(matches!(run.outcome(), Some(Outcome::Applied { .. })));
                let working = doc.working.as_ref().expect("working revision");
                assert_eq!(std::fs::read(&working.path).unwrap(), ocr_bytes);
                let mut edits = doc.edits.clone().unwrap();
                assert!(
                    edits.on_page(0).any(|entity| entity.id == added_id),
                    "live annotation draft must survive OCR retry"
                );
                // First undo reverts only the single OCR entry, keeping the earlier annotation.
                assert!(edits.step(Direction::Undo, false).unwrap());
                assert!(edits.on_page(0).any(|entity| entity.id == added_id));
                // Second undo reverts the annotation itself, leaving history clean.
                assert!(edits.step(Direction::Undo, false).unwrap());
                assert!(!edits.can_undo());
            });
        });

        let _ = std::fs::remove_dir_all(root);
    }
}
