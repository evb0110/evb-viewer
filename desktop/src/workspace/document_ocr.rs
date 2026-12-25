//! The document's OCR run (M20, section 11.1 items 4 and 5). It belongs to the shared document, so
//! it goes on while its tab is in the background and every view shows it. Its validated result is
//! committed once, through the store, on a worker that holds the document's directory as a Save
//! does; a Save of the document waits while it applies.
use super::{SharedDocument, session};
use crate::{
    jobs,
    ocr::{
        chooser::{Pages, Settings},
        run::{self, Event, Finish, Request},
        session::{self as ocr_session, Outcome, Status},
    },
    pilot_edit::PilotEdit,
};
use futures::StreamExt;
use gpui::Context;
use serde_json::json;
use std::sync::Arc;

impl SharedDocument {
    /// Starts OCR of `pages` with the document's chosen settings. Returns the error key on refusal.
    pub fn start_ocr(&mut self, pages: Pages, cx: &mut Context<Self>) -> Result<(), &'static str> {
        self.run_ocr(pages.clone(), pages, cx)
    }

    /// What a stopped run left to read, while the document still has the pages it finished.
    pub fn ocr_rest(&self) -> Option<&ocr_session::Rest> {
        let revision = self.edits.as_ref()?.file_revision();
        let rest = self.ocr.rest.as_ref()?;
        (rest.revision == revision).then_some(rest)
    }

    /// The run that was just committed left `unread` of its `chosen` pages.
    fn leave_ocr_rest(&mut self, settings: Settings, chosen: Pages, unread: Pages) {
        let edits = self.edits.as_ref().filter(|_| unread.count() > 0);
        self.ocr.rest = edits.map(|edits| ocr_session::Rest {
            settings,
            chosen,
            unread,
            revision: edits.file_revision(),
        });
    }

    /// Goes on with the pages a stopped run left.
    pub fn continue_ocr(&mut self, cx: &mut Context<Self>) -> Result<(), &'static str> {
        let rest = self.ocr_rest().ok_or("errors.ocr.noValidPages")?.clone();
        self.run_ocr(rest.chosen, rest.unread, cx)
    }

    /// `pages` are the ones to read of those the reader has `chosen`.
    fn run_ocr(
        &mut self,
        chosen: Pages,
        pages: Pages,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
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
        });
        let settings = self.ocr.settings.clone();
        self.ocr.own_languages = true;
        crate::shell::settings::Settings::remember_ocr_languages(&self.ocr.settings.languages, cx);
        self.ocr.handle = Some(handle.clone());
        self.ocr.stopping = false;
        self.ocr.unseen = false;
        self.ocr.status = Status::Running(run::Phase::Preparing);
        self.ocr.estimate = Default::default();
        session::log(
            json!({"event": "ocr-started", "languages": self.ocr.settings.languages}),
            cx,
        );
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
                            // The page counts still on their way when the reader stopped.
                            let late = matches!(phase, run::Phase::Processing { .. })
                                && document
                                    .ocr
                                    .handle
                                    .as_ref()
                                    .is_some_and(run::Handle::keeping);
                            if !late && matches!(document.ocr.status, Status::Running(_)) {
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
                    other => {
                        let read = basis.revision();
                        let _ = this
                            .update(cx, |document, cx| document.end_ocr(other, read, &pages, cx));
                        return;
                    }
                };
                // Adoption: the store commits the copy if the bytes it read are still current.
                let Ok(Some((edits, revision, notes))) = this.update(cx, |document, cx| {
                    let edits = document.edits.clone()?;
                    document.ocr.status = Status::Applying;
                    session::log(json!({"event": "ocr-applying"}), cx);
                    cx.notify();
                    Some((edits, document.revision.clone(), document.notes.clone()))
                }) else {
                    return;
                };
                let (candidate, outline) = candidate;
                let stopped = handle.clone();
                let basis = basis.clone();
                let committed = cx
                    .background_executor()
                    .spawn(async move {
                        let result =
                            edits.adopt_ocr(&basis, &revision, candidate.path(), &notes, &|| {
                                stopped.cancelled()
                            });
                        drop(candidate);
                        result
                    })
                    .await;
                let _ = this.update(cx, |document, cx| match committed {
                    Ok(adopted) => {
                        let unread = Pages::of(&outline.unread);
                        document.ocr_committed(adopted, &pages, outline, cx);
                        document.leave_ocr_rest(settings, chosen, unread);
                    }
                    Err(error) if error.code == "cancelled" => {
                        document.finish_ocr(Outcome::Cancelled, cx)
                    }
                    Err(error) if error.code == "revision" => {
                        document.finish_ocr(Outcome::Changed, cx)
                    }
                    Err(error) => document.finish_ocr(
                        Outcome::Failed {
                            code: format!("adopt:{}", error.code),
                            outline: Default::default(),
                        },
                        cx,
                    ),
                });
                return;
            }
        })
        .detach();
        cx.notify();
        Ok(())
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

    /// Stops reading and adds the finished pages to the document as one undoable change.
    pub fn keep_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.can_keep() {
            self.ocr.keep();
            session::log(json!({"event": "ocr-keep-requested"}), cx);
            cx.notify();
        }
    }

    /// Stops the run before its result is committed. The finished pages go too.
    pub fn cancel_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.active() {
            self.ocr.cancel();
            session::log(json!({"event": "ocr-cancel-requested"}), cx);
            cx.notify();
        }
    }

    pub(crate) fn ocr_committed(
        &mut self,
        adopted: crate::pilot_edit::Adopted,
        pages: &Pages,
        outline: run::Outline,
        cx: &mut Context<Self>,
    ) {
        self.bytes_committed(adopted, cx);
        if let Some(offer) = &mut self.scan.ocr_offer {
            let revision = self.edits.as_ref().map_or(1, PilotEdit::file_revision);
            offer.cover(revision, outline.pages_with_text());
            // The errors name no page that a later run could be asked for: such a run covers none.
            if outline.errors.is_empty() {
                let unread = &outline.unread;
                let read = pages
                    .numbers()
                    .filter(|page| unread.binary_search(page).is_err());
                offer.cover(revision, read);
            }
        }
        self.finish_ocr(Outcome::Applied { outline }, cx);
    }

    /// Ends a run of `pages` that wrote nothing. `read` is the file revision it read.
    pub(crate) fn end_ocr(
        &mut self,
        finish: Finish,
        read: u64,
        pages: &Pages,
        cx: &mut Context<Self>,
    ) {
        // Every page has text then. The engine names only the first 10,000.
        if let (Finish::NothingToDo(_), Some(offer)) = (&finish, &mut self.scan.ocr_offer) {
            offer.cover(read, pages.numbers());
        }
        let outcome = match finish {
            Finish::Cancelled => Outcome::Cancelled,
            Finish::NothingToDo(outline) => Outcome::NothingToDo { outline },
            Finish::Failed { code, outline } => Outcome::Failed { code, outline },
            Finish::Written(..) => unreachable!("a written result is adopted"),
        };
        self.finish_ocr(outcome, cx);
    }

    /// Whether the notice of the cleanup that made this document offers OCR.
    pub fn offers_ocr(&self) -> bool {
        self.scan
            .ocr_offer
            .as_ref()
            .is_some_and(|offer| offer.stands(self.total_pages as u32))
    }

    fn finish_ocr(&mut self, outcome: Outcome, cx: &mut Context<Self>) {
        let event = match &outcome {
            Outcome::Cancelled => "cancelled".to_owned(),
            Outcome::Applied { .. } => "applied".to_owned(),
            Outcome::NothingToDo { .. } => "nothing-to-do".to_owned(),
            Outcome::Changed => "changed".to_owned(),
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
        self.ocr.unseen = true;
        self.ocr.status = Status::Finished(outcome);
        self.ocr.handle = None;
        self.ocr.stopping = false;
        self.ocr.generation += 1;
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
                    doc.start_ocr(Pages::All { count: 1 }, cx),
                    Err("errors.ocr.disabled"),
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
                    document.ocr_committed(adopted, &pages, Default::default(), cx);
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
    fn what_a_stopped_run_left_belongs_to_the_revision_with_its_finished_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{history::ledger::Direction, pilot_edit::NoteDrafts};
        let (root, document) = cleaned("stopped-rest", cx);
        let pdf = root.join("cleaned.pdf");
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let candidate = root.join("kept.pdf");
        std::fs::write(&candidate, b"%PDF-1.7 page one has text\n%%EOF\n").unwrap();
        cx.update(|cx| {
            document.update(cx, |document, cx| {
                let edits = document.edits.clone().unwrap();
                let basis = edits.ocr_basis().unwrap();
                let adopted = edits
                    .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
                    .unwrap();
                let outline = run::Outline {
                    read: 1,
                    textless: 1,
                    unread: vec![2],
                    ..Default::default()
                };
                let all = Pages::All { count: 2 };
                document.ocr_committed(adopted, &all, outline, cx);
                document.leave_ocr_rest(Settings::default(), all, Pages::of(&[2]));
                assert!(document.offers_ocr(), "page 2 was not read");
                let left = document.ocr_rest().expect("page 2 is left");
                assert_eq!(left.unread, Pages::Ranges(vec![(2, 2)]));

                let step = |direction, document: &mut SharedDocument, cx: &mut Context<_>| {
                    let mut edits = document.edits.clone().unwrap();
                    assert!(edits.step(direction, false).unwrap());
                    document.set_edits("tab-1", edits, cx);
                };
                // One Undo takes the finished pages away, so going on would leave them out.
                step(Direction::Undo, document, cx);
                assert!(!document.unsaved());
                assert!(document.ocr_rest().is_none());
                assert!(document.continue_ocr(cx).is_err());
                step(Direction::Redo, document, cx);
                assert!(document.ocr_rest().is_some());
            });
        });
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
                    document.end_ocr(Finish::NothingToDo(outline), read, &pages, cx);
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
}
