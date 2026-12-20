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
        session::{self as ocr_session, Outcome, Status},
    },
};
use futures::StreamExt;
use gpui::Context;
use serde_json::json;
use std::sync::Arc;

impl SharedDocument {
    /// Starts OCR of `pages` with the document's chosen settings. Returns the error key on refusal.
    pub fn start_ocr(&mut self, pages: Pages, cx: &mut Context<Self>) -> Result<(), &'static str> {
        if self.ocr.active() {
            return Err("errors.ocr.alreadyRunning");
        }
        if self.saving || self.paging {
            return Err("errors.ocr.disabled");
        }
        let edits = self.edits.as_ref().ok_or("errors.ocr.noDocument")?;
        let basis = edits.ocr_basis().map_err(|_| "errors.ocr.noDocument")?;
        let supervisor = jobs::app().map_err(|_| "errors.ocr.start")?;
        let models = ocr_session::models(cx);
        let request = Request {
            input: basis.input.clone(),
            pages,
            settings: self.ocr.settings.clone(),
            owner: self.key,
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let handle = run::start(request, models, supervisor, move |event| {
            let _ = tx.unbounded_send(event);
        });
        self.ocr.handle = Some(handle.clone());
        self.ocr.stopping = false;
        self.ocr.unseen = false;
        self.ocr.status = Status::Running(run::Phase::Preparing);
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
                            if matches!(document.ocr.status, Status::Running(_)) {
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
                        let _ = this.update(cx, |document, cx| document.end_ocr(other, cx));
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
                    Ok(adopted) => document.ocr_committed(adopted, outline, cx),
                    Err(error) if error.code == "cancelled" => {
                        document.end_ocr(Finish::Cancelled, cx)
                    }
                    Err(error) if error.code == "revision" => {
                        document.finish_ocr(Status::Finished(Outcome::Changed), cx)
                    }
                    Err(error) => document.end_ocr(
                        Finish::Failed {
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
    fn bytes_committed(&mut self, adopted: crate::pilot_edit::Adopted, cx: &mut Context<Self>) {
        if let Some(edits) = &mut self.edits {
            edits.ocr_adopted(adopted);
            self.working = edits.working().map(Arc::new);
        }
        self.generation += 1;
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

    fn ocr_committed(
        &mut self,
        adopted: crate::pilot_edit::Adopted,
        outline: run::Outline,
        cx: &mut Context<Self>,
    ) {
        self.bytes_committed(adopted, cx);
        self.finish_ocr(Status::Finished(Outcome::Applied { outline }), cx);
    }

    fn end_ocr(&mut self, finish: Finish, cx: &mut Context<Self>) {
        let status = match finish {
            Finish::Cancelled => Status::Idle,
            Finish::NothingToDo(outline) => Status::Finished(Outcome::NothingToDo { outline }),
            Finish::Failed { code, outline } => Status::Finished(Outcome::Failed { code, outline }),
            Finish::Written(..) => unreachable!("a written result is adopted"),
        };
        self.finish_ocr(status, cx);
    }

    fn finish_ocr(&mut self, status: Status, cx: &mut Context<Self>) {
        let outcome = match &status {
            Status::Idle => "cancelled".to_owned(),
            Status::Finished(Outcome::Applied { .. }) => "applied".to_owned(),
            Status::Finished(Outcome::NothingToDo { .. }) => "nothing-to-do".to_owned(),
            Status::Finished(Outcome::Changed) => "changed".to_owned(),
            Status::Finished(Outcome::Failed { code, .. }) => format!("failed:{code}"),
            _ => "unknown".to_owned(),
        };
        session::log(json!({"event": "ocr-finished", "outcome": outcome}), cx);
        self.ocr.unseen = status != Status::Idle;
        self.ocr.status = status;
        self.ocr.handle = None;
        self.ocr.stopping = false;
        self.ocr.generation += 1;
        cx.notify();
    }
}
