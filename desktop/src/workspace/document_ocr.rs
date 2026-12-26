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
        session::{self as ocr_session, Discard, KeptOcr, Outcome, Run, Status},
    },
    pilot_edit::{Committed, PilotEdit},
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
                    let result = KeptOcr {
                        basis: basis.clone(),
                        candidate,
                        outline,
                        revision: document.revision.clone(),
                        generation: start_generation,
                        bytes_version: start_bytes_version,
                        protected: start_protected,
                    };
                    document.adopt_ocr_written(
                        run.clone(),
                        Arc::new(result),
                        Some(handle.clone()),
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

    /// First adoption and Retry use the same live document checks. Only the original
    /// attempt listens to the engine stop handle. A retry owns its output until it settles.
    fn adopt_ocr_written(
        &mut self,
        run: Arc<Run>,
        result: Arc<KeptOcr>,
        stopped: Option<run::Handle>,
        cx: &mut Context<Self>,
    ) {
        let retry = self.ocr.has_kept();
        let Some(mut edits) = self
            .edits
            .as_ref()
            .filter(|edits| {
                self.revision == result.revision
                    && self.generation == result.generation
                    && self.protected == result.protected
                    && edits.bytes() == result.bytes_version
                    && edits.file_revision() == result.basis.revision()
            })
            .cloned()
        else {
            if retry {
                self.ocr.hold_kept(&run, Some(result), Outcome::Changed);
                cx.notify();
            } else {
                self.finish_ocr(&run, Outcome::Changed, cx);
            }
            return;
        };
        edits.review = self.review.snapshot();
        self.ocr.status = Status::Applying;
        session::log(json!({"event": "ocr-applying", "retry": retry}), cx);
        cx.notify();
        let notes = self.notes.clone();
        let task = cx.background_executor().spawn(async move {
            let committed = edits.adopt_ocr(
                &result.basis,
                &result.revision,
                result.candidate.path(),
                &notes,
                &|| stopped.as_ref().is_some_and(run::Handle::cancelled),
            );
            let size = if committed.is_err() {
                std::fs::metadata(result.candidate.path())
                    .ok()
                    .map(|m| m.len())
            } else {
                None
            };
            (result, committed, size, edits.store_root())
        });
        cx.spawn(async move |this, cx| {
            let (result, committed, size_bytes, store_root) = task.await;
            let _ = this.update(cx, |document, cx| {
                let outcome = match committed {
                    Ok(adopted) => {
                        document.ocr.pending = None;
                        document.ocr_committed(&run, adopted, result.outline.clone(), cx);
                        return;
                    }
                    Err(error) if error.code == "cancelled" => Outcome::Cancelled,
                    Err(error) if error.code == "revision" => Outcome::Changed,
                    Err(error) if error.code == "file-changed" => Outcome::FileChanged,
                    Err(error) if crate::pilot_edit::is_storage_refusal(&error) => Outcome::Kept {
                        folder: ocr_storage_folder(&error, store_root.as_deref(), cx),
                        size_bytes,
                        uncertain: matches!(
                            error.user_reason,
                            Some(crate::engine::UserReason::ChangeUncertain)
                        ),
                        outline: result.outline.clone(),
                    },
                    Err(error) => Outcome::Failed {
                        code: format!("adopt:{}", error.code),
                        outline: result.outline.clone(),
                    },
                };
                if retry || matches!(outcome, Outcome::Kept { .. }) {
                    document.ocr.hold_kept(&run, Some(result), outcome);
                    ocr_session::models_changed(cx);
                    cx.notify();
                } else {
                    document.finish_ocr(&run, outcome, cx);
                }
            });
        })
        .detach();
    }

    pub fn retry_kept_ocr(&mut self, cx: &mut Context<Self>) {
        if crate::application::update::accepting(cx)
            && !self.ocr.active()
            && !self.saving
            && !self.paging
            && !self.correcting
            && let Some(pending) = &self.ocr.pending
            && let Some(result) = &pending.checked
        {
            self.adopt_ocr_written(pending.run.clone(), result.clone(), None, cx);
        }
    }

    /// A discard cannot undo a replacement that already landed. Resolve that
    /// case exactly as Retry does so that the reader gets the normal Undo.
    pub fn discard_kept_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.active() || self.saving || self.paging || self.correcting {
            return;
        }
        let Some(pending) = &mut self.ocr.pending else {
            return;
        };
        if !pending.uncertain {
            self.release_ocr(cx);
            return;
        }
        let Some(result) = pending.checked.clone() else {
            return;
        };
        let Some(edits) = self.edits.clone() else {
            return;
        };
        let run = pending.run.clone();
        pending.discard = Discard::Checking;
        self.ocr.status = Status::Applying;
        cx.notify();
        let folder = edits.store_root();
        let task = cx.background_executor().spawn(async move {
            let checked = edits.check_ocr(result.candidate.path()).await;
            (checked, result, edits)
        });
        cx.spawn(async move |this, cx| {
            let (checked, result, edits) = task.await;
            // Claim this exact read on the application thread before allowing
            // any mutation. A confirmed close revokes it, Cancel does not.
            let accepted = this.update(cx, |doc, _| {
                let Some(pending) = &mut doc.ocr.pending else {
                    return false;
                };
                if pending.discard != Discard::Checking || !Arc::ptr_eq(&pending.run, &run) {
                    return false;
                }
                pending.discard = Discard::NotAsked;
                true
            });
            if !matches!(accepted, Ok(true)) {
                return;
            }
            let settled = match checked {
                Ok(checked) => {
                    let basis = result.basis.clone();
                    cx.background_executor()
                        .spawn(async move { edits.settle_ocr(&basis, checked) })
                        .await
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |doc, cx| match settled {
                Ok(Some(adopted)) => {
                    doc.ocr.pending = None;
                    doc.ocr_committed(&run, adopted, result.outline.clone(), cx);
                }
                Ok(None) => doc.release_ocr(cx),
                Err(error) => {
                    let outcome = Outcome::Kept {
                        folder: ocr_storage_folder(&error, folder.as_deref(), cx),
                        size_bytes: None,
                        uncertain: true,
                        outline: result.outline.clone(),
                    };
                    doc.ocr.hold_kept(&run, Some(result), outcome);
                    if let Some(pending) = &mut doc.ocr.pending {
                        pending.discard = Discard::Unresolved;
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn release_ocr(&mut self, cx: &mut Context<Self>) {
        if let Some(kept) = self.ocr.pending.take() {
            session::log(json!({"event": "ocr-kept-discarded"}), cx);
            self.finish_ocr(&kept.run, Outcome::Cancelled, cx);
        }
    }

    /// A25 Apply: the review's word corrections become one undoable working revision. The task
    /// answers once the document holds them, or why not.
    pub fn apply_correction(
        &mut self,
        page: crate::ocr::review::Page,
        correction: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<Result<(), String>>> {
        if self.saving || self.correcting || self.paging || self.ocr.active() {
            return None;
        }
        let mut edits = self.edits.clone()?;
        edits.review = self.review.snapshot();
        let basis = edits.ocr_basis().ok()?;
        self.correcting = true;
        cx.notify();
        let revision = self.revision.clone();
        let notes = self.notes.clone();
        let committed = cx
            .background_executor()
            .spawn(async move { edits.correct_ocr(&basis, &revision, &page, &correction, &notes) });
        Some(cx.spawn(async move |this, cx| {
            let committed = committed.await;
            this.update(cx, |document, cx| {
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
            Outcome::FileChanged => "file-changed".to_owned(),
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
        let mut edits = PilotEdit::new(pdf.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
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

    fn prepare_ocr(
        cx: &mut gpui::TestAppContext,
        document: &gpui::Entity<SharedDocument>,
        candidate: run::Candidate,
    ) -> (Arc<Run>, Arc<KeptOcr>) {
        cx.update(|cx| {
            document.update(cx, |doc, _| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
                let edits = doc.edits.as_ref().unwrap();
                let result = KeptOcr {
                    basis: Arc::new(edits.ocr_basis().unwrap()),
                    candidate,
                    outline: Default::default(),
                    revision: doc.revision.clone(),
                    generation: doc.generation,
                    bytes_version: edits.bytes(),
                    protected: doc.protected,
                };
                (run, Arc::new(result))
            })
        })
    }

    #[gpui::test]
    fn ocr_refusal_at_first_store_manifest(cx: &mut gpui::TestAppContext) {
        check_ocr_retry(
            cx,
            "manifest-temp-written",
            std::io::ErrorKind::StorageFull,
            true,
        );
    }

    #[gpui::test]
    fn ocr_refusal_at_revision_copy(cx: &mut gpui::TestAppContext) {
        check_ocr_retry(cx, "revision-copy", std::io::ErrorKind::StorageFull, false);
    }

    #[gpui::test]
    fn ocr_refusal_at_file_sync(cx: &mut gpui::TestAppContext) {
        check_ocr_retry(
            cx,
            "revision-file-sync",
            std::io::ErrorKind::StorageFull,
            false,
        );
    }

    #[gpui::test]
    fn ocr_refusal_at_manifest_write(cx: &mut gpui::TestAppContext) {
        check_ocr_retry(
            cx,
            "manifest-temp-written",
            std::io::ErrorKind::StorageFull,
            false,
        );
    }

    #[gpui::test]
    fn ocr_refusal_at_directory_sync(cx: &mut gpui::TestAppContext) {
        check_ocr_retry(
            cx,
            "revision-directory-sync",
            std::io::ErrorKind::StorageFull,
            false,
        );
    }

    #[gpui::test]
    fn ocr_refusal_at_generic_io_error(cx: &mut gpui::TestAppContext) {
        check_ocr_retry(cx, "revision-file-sync", std::io::ErrorKind::Other, false);
    }

    fn check_ocr_retry(
        cx: &mut gpui::TestAppContext,
        point: &'static str,
        kind: std::io::ErrorKind,
        first_manifest: bool,
    ) {
        use crate::history::ledger::Direction;
        use crate::store::drill::testing as hooks;
        let (root, pdf, original_bytes, document) =
            kept_ocr_fixture(&format!("ocr-kept-point-{point}"), cx);
        let scratch_root = root.join("job-scratch");
        let mut ocr_bytes = crate::whiteboard::build_blank_pdf(1);
        ocr_bytes.extend_from_slice(format!("\n%ocr-result-{point}\n").as_bytes());
        let output = jobs::Output::for_test(&scratch_root);
        std::fs::write(&output.path, &ocr_bytes).unwrap();
        let candidate_path = output.path.clone();
        let candidate_dir = candidate_path.parent().unwrap().to_path_buf();
        let candidate = run::Candidate { output };

        // Fail either the very first store write or the subsequent rewrite of an existing document.
        if !first_manifest {
            cx.read(|cx| {
                let doc = document.read(cx);
                let edits = doc.edits.as_ref().unwrap();
                let basis = edits.ocr_basis().unwrap();
                assert_eq!(
                    edits
                        .adopt_ocr(&basis, &doc.revision, &pdf, &Default::default(), &|| true)
                        .unwrap_err()
                        .code,
                    "cancelled"
                );
            });
        }
        let (run, result) = prepare_ocr(cx, &document, candidate);

        hooks::on(point, move || Err(std::io::Error::from(kind)));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.adopt_ocr_written(run.clone(), result, Some(Default::default()), cx);
            });
        });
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
                if first_manifest {
                    assert!(doc.edits.as_ref().unwrap().projection().directory.is_none());
                }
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
            document.update(cx, |doc, cx| {
                doc.retry_kept_ocr(cx);
                doc.retry_kept_ocr(cx);
                doc.discard_kept_ocr(cx);
                assert!(doc.ocr.applying());
            });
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

    #[gpui::test]
    fn discard_uncertain_ocr_settles_before_releasing_the_checked_pdf(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{history::ledger::Direction, store::drill::testing as hooks};
        for landed in [false, true] {
            let (root, pdf, original, doc) = kept_ocr_fixture("discard-uncertain", cx);
            let manifest = cx.read(|cx| {
                let d = doc.read(cx);
                let edits = d.edits.as_ref().unwrap();
                let basis = edits.ocr_basis().unwrap();
                assert_eq!(
                    edits
                        .adopt_ocr(&basis, &d.revision, &pdf, &Default::default(), &|| true)
                        .unwrap_err()
                        .code,
                    "cancelled"
                );
                root.join("store/documents")
                    .join(edits.directory_id().unwrap())
                    .join("manifest.json")
            });
            let output = jobs::Output::for_test(&root.join("scratch"));
            let path = output.path.clone();
            let mut bytes = original.clone();
            bytes.extend_from_slice(b"\n%recognized\n");
            std::fs::write(&path, &bytes).unwrap();
            let (run, result) = prepare_ocr(cx, &doc, run::Candidate { output });
            let restore = hooks::lose_change(manifest, landed);
            cx.update(|cx| {
                doc.update(cx, |d, cx| {
                    d.adopt_ocr_written(run.clone(), result, Some(Default::default()), cx)
                })
            });
            cx.run_until_parked();
            hooks::clear();
            let job = cx.read(|cx| doc.read(cx).ocr_job().unwrap());
            cx.update(|cx| doc.update(cx, |d, cx| d.discard_kept_ocr(cx)));
            cx.run_until_parked();
            assert!(path.exists() && run.outcome().is_none());
            cx.read(|cx| {
                let d = doc.read(cx);
                assert_eq!(d.ocr_job(), Some(job));
                assert!(matches!(
                    d.ocr.status,
                    Status::Finished(Outcome::Kept {
                        uncertain: true,
                        ..
                    })
                ));
            });
            restore();
            cx.update(|cx| {
                doc.update(cx, |d, cx| {
                    d.discard_kept_ocr(cx);
                    d.retry_kept_ocr(cx);
                    assert!(d.ocr.applying());
                })
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let d = doc.read(cx);
                assert!(!d.ocr.has_kept());
                let mut edits = d.edits.clone().unwrap();
                assert!(!edits.uncertain());
                if landed {
                    assert!(matches!(run.outcome(), Some(Outcome::Applied { .. })));
                    assert_eq!(
                        std::fs::read(&d.working.as_ref().unwrap().path).unwrap(),
                        bytes
                    );
                    assert!(edits.step(Direction::Undo, false).unwrap());
                } else {
                    assert_eq!(run.outcome(), Some(&Outcome::Cancelled));
                }
                assert!(!edits.can_undo());
            });
            assert!(!path.exists());
            assert_eq!(std::fs::read(pdf).unwrap(), original);
            std::fs::remove_dir_all(root).unwrap();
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

        for (stopped, landed) in [(false, false), (false, true), (true, false), (true, true)] {
            let (root, pdf, original_bytes, document) =
                kept_ocr_fixture(&format!("ocr-uncertain-{stopped}-{landed}"), cx);
            // Materialize the store directory first so the OCR commit is a `mutate` (not `create`).
            let manifest_path = cx.update(|cx| {
                document.update(cx, |doc, _| {
                    let edits = doc.edits.as_ref().unwrap();
                    let basis = edits.ocr_basis().unwrap();
                    assert_eq!(
                        edits
                            .adopt_ocr(&basis, &doc.revision, &pdf, &Default::default(), &|| true)
                            .unwrap_err()
                            .code,
                        "cancelled"
                    );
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
            let candidate = run::Candidate { output };

            let (run, result) = prepare_ocr(cx, &document, candidate);

            // A stopped reader may already have pending pages when the writer
            // returns this PDF. Keep one decision and prefer the checked bytes.
            let pending_job = stopped.then(|| {
                cx.update(|cx| {
                    document.update(cx, |doc, _| {
                        doc.ocr.hold_kept(
                            &run,
                            None,
                            Outcome::Failed {
                                code: "app-disk-full".into(),
                                outline: Default::default(),
                            },
                        );
                        doc.ocr_job().unwrap()
                    })
                })
            });
            let restore_manifest = hooks::lose_change(manifest_path.clone(), landed);
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.adopt_ocr_written(run.clone(), result, Some(Default::default()), cx);
                });
            });
            cx.run_until_parked();
            hooks::clear();

            let pending_job = cx.read(|cx| {
                let doc = document.read(cx);
                let job = doc.ocr_job().unwrap();
                if let Some(before) = pending_job {
                    assert_eq!(job, before);
                }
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
                job
            });

            // While manifest is still unreadable, Retry stays uncertain and keeps the result.
            cx.update(|cx| {
                document.update(cx, |doc, cx| doc.retry_kept_ocr(cx));
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let doc = document.read(cx);
                assert_eq!(doc.ocr_job(), Some(pending_job));
                assert!(doc.ocr.has_kept(), "unreadable manifest must keep result");
            });

            // Restore the disk manifest (either prior or landed) and retry.
            restore_manifest();
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.retry_kept_ocr(cx);
                    doc.retry_kept_ocr(cx);
                    doc.discard_kept_ocr(cx);
                    assert!(doc.ocr.applying());
                });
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
            let candidate = run::Candidate { output };

            let (run, result) = prepare_ocr(cx, &document, candidate);

            hooks::on("revision-copy", || {
                Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
            });
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.adopt_ocr_written(run.clone(), result, Some(Default::default()), cx);
                });
            });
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

            cx.read(|cx| {
                let doc = document.read(cx);
                let expected = if reason == "file-replaced" {
                    Outcome::FileChanged
                } else {
                    Outcome::Changed
                };
                assert!(doc.ocr.has_kept());
                assert_eq!(doc.ocr.status, Status::Finished(expected));
                assert_eq!(std::fs::read(&candidate_path).unwrap(), ocr_bytes);
                assert!(
                    !doc.edits.as_ref().unwrap().can_undo(),
                    "stale OCR result must not be applied after {reason}"
                );
            });
            cx.update(|cx| document.update(cx, |doc, cx| doc.discard_kept_ocr(cx)));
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
        let candidate = run::Candidate { output };

        let (run, result) = prepare_ocr(cx, &document, candidate);

        hooks::on("revision-copy", || {
            Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
        });
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.adopt_ocr_written(run.clone(), result, Some(Default::default()), cx);
            });
        });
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
                    edits.get(&added_id).is_some(),
                    "live annotation draft must survive OCR retry"
                );
                // First undo reverts only the single OCR entry, keeping the earlier annotation.
                assert!(edits.step(Direction::Undo, false).unwrap());
                assert!(edits.get(&added_id).is_some());
                // Second undo reverts the annotation itself, leaving history clean.
                assert!(edits.step(Direction::Undo, false).unwrap());
                assert!(!edits.can_undo());
            });
        });

        let _ = std::fs::remove_dir_all(root);
    }
}
