//! The document's OCR run (M20, section 11.1 items 4 and 5). It belongs to the shared document, so
//! it goes on while its tab is in the background and every view shows it. Its validated result is
//! committed once, through the store, on a worker that holds the document's directory as a Save
//! does; a Save of the document waits while it applies.
use super::{SharedDocument, session};
use crate::{
    history::pages::PageMap,
    jobs::{self, files},
    ocr::{
        chooser::Pages,
        run::{self, Event, Finish, Request},
        session::{self as ocr_session, Outcome, Run, Status},
    },
    pilot_edit::{Committed, DuringSave, OcrBasis, PilotEdit},
};
use futures::StreamExt;
use gpui::{AppContext as _, Context};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
fn on_mains() -> bool {
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSGetTimeRemainingEstimate() -> f64;
    }
    // SAFETY: no arguments or ownership transfer. Only kIOPSTimeRemainingUnlimited is AC.
    unsafe { IOPSGetTimeRemainingEstimate() == -2.0 }
}

#[cfg(target_os = "linux")]
fn on_mains() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return false;
    };
    let mut battery = false;
    let mut online = false;
    for entry in entries {
        let Ok(e) = entry else { return false };
        let read = |name: &str| std::fs::read_to_string(e.path().join(name)).unwrap_or_default();
        match read("type").trim() {
            "" | "Unknown" => return false,
            "Battery" => {
                battery = true;
                if !matches!(read("status").trim(), "Charging" | "Full" | "Not charging") {
                    return false;
                }
            }
            _ => online |= read("online").trim() == "1",
        }
    }
    !battery || online
}

#[cfg(target_os = "windows")]
fn on_mains() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: the output pointer is valid for the duration of the call.
    unsafe { GetSystemPowerStatus(&mut status) != 0 && status.ACLineStatus == 1 }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn on_mains() -> bool {
    false
}

impl SharedDocument {
    pub fn suggest_ocr(
        &mut self,
        revision: Arc<str>,
        sample: Option<[u32; 2]>,
        cx: &mut Context<Self>,
    ) -> Option<ocr_session::Request> {
        if self.ocr.sample != sample {
            self.ocr.revised();
            self.ocr.sample = sample;
        }
        let sample = sample?;
        if self.ocr.origin != ocr_session::Origin::Default || self.ocr.status != Status::Idle {
            return None;
        }
        if let Some(request) = self.ocr.pending.upgrade() {
            return Some(request);
        }
        let request = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let pending = Arc::downgrade(&request);
        self.ocr.pending = pending.clone();
        let (path, lease) = self.view_source();
        let worker = pending.clone();
        let models = ocr_session::models(cx);
        let allow_scan = crate::viewport::speculative_admission_allowed(cx);
        let task = cx.background_spawn(async move {
            use crate::{
                engine,
                ledger::{host_available_memory_or_last, resources::Resources},
                store::reach,
            };
            let supervisor = jobs::existing_app()?;
            let phase = |scan: bool| {
                let deadline = Instant::now() + Duration::from_secs(5);
                let file = path.clone();
                let supervisor = supervisor.clone();
                let worker = worker.clone();
                let revision = revision.clone();
                let models = models.clone();
                let lease = lease.clone();
                reach::within(
                    &path,
                    deadline.saturating_duration_since(Instant::now()),
                    move || {
                        let _lease = lease;
                        let current = || {
                            Instant::now() < deadline
                                && !supervisor.probe_interrupted()
                                && worker
                                    .upgrade()
                                    .is_some_and(|r| r.load(std::sync::atomic::Ordering::Relaxed))
                                && engine::file_revision(&file)
                                    .is_ok_and(|r| r == revision.as_ref())
                        };
                        if reach::is_known_silent(&file) || !current() {
                            return None;
                        }
                        let mut inputs = vec![file.as_path()];
                        let model;
                        let kind = if scan {
                            if Resources::current().worker(None).0 <= 2
                                || host_available_memory_or_last().is_none_or(|n| n < 2 << 30)
                                || !on_mains()
                                || models.state("eng") != crate::ocr::models::State::Installed
                            {
                                return None;
                            }
                            model = models.path("eng");
                            inputs.push(&model);
                            "ocr-scan-language"
                        } else {
                            "ocr-language"
                        };
                        let report = supervisor.probe_language(
                            &worker,
                            &inputs,
                            json!({"kind":kind,"options":sample}),
                            deadline,
                        )?;
                        current().then_some(report)
                    },
                )?
            };
            let text = phase(false)?;
            if text == "Empty" && allow_scan && sample[0] > 1 {
                phase(true)
            } else {
                Some(text)
            }
        });
        cx.spawn(async move |this, cx| {
            let report = task.await.unwrap_or_default();
            let _ = this.update(cx, |doc, cx| {
                doc.ocr.accept(&pending, &report);
                cx.notify();
            });
        })
        .detach();
        Some(request)
    }

    fn ocr_basis(&self) -> Option<OcrBasis> {
        self.edits
            .as_ref()?
            .ocr_basis_for(self.expected_file_revision())
    }

    /// Starts OCR of `pages` with the document's chosen settings. Returns the run, or the error
    /// key on refusal.
    pub fn start_ocr(
        &mut self,
        pages: Pages,
        cx: &mut Context<Self>,
    ) -> Result<Arc<Run>, &'static str> {
        if crate::application::update::sealed(cx) {
            return Err("updates.restartingStatus");
        }
        if self.ocr.active() {
            return Err("errors.ocr.alreadyRunning");
        }
        if self.changing_bytes() || self.ocr_save.is_some() {
            return Err("errors.ocr.disabled");
        }
        let basis = self.ocr_basis().ok_or("errors.ocr.noDocument")?;
        let supervisor = jobs::app().map_err(|error| {
            crate::app_log::error(&format!("cannot start OCR (job supervisor): {error}"));
            "errors.ocr.start"
        })?;
        let models = ocr_session::models(cx);
        let mut settings = self.ocr.settings.clone();
        let changed = self.ocr.sample != pages.sample();
        if changed && let ocr_session::Origin::Suggested(previous) = &self.ocr.origin {
            settings.languages.clone_from(previous);
        }
        let basis = Arc::new(basis);
        let request = Request {
            basis: basis.clone(),
            pages: pages.clone(),
            settings,
            owner: self.key,
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let handle = run::start(request, models, supervisor.clone(), move |event| {
            let _ = tx.unbounded_send(event);
        })
        .map_err(|error| {
            crate::app_log::error(&format!("cannot start OCR worker: {error}"));
            "errors.ocr.start"
        })?;
        if changed {
            self.ocr.revised();
        }
        let run = Run::new(self.ocr.settings.clone(), pages, handle.clone());
        self.ocr.begin(run.clone());
        // The reader has moved on to text recognition, so the cleanup notice has done its work.
        self.scan.close_notice();
        if self.ocr.origin == ocr_session::Origin::Manual {
            crate::shell::settings::Settings::set_preference(
                crate::shell::settings::PreferenceEdit::OcrLanguages(
                    self.ocr.settings.languages.clone(),
                ),
                cx,
            );
        }
        crate::app_log::job(cx.entity_id(), "ocr", "started");
        let admitted = run.clone();
        session::log(
            json!({"event": "ocr-started", "languages": self.ocr.settings.languages}),
            cx,
        );
        let read = basis.revision();
        let started = self.generation;
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                let finish = match event {
                    Event::Phase(phase) => {
                        let _ = this.update(cx, |document, cx| {
                            // The candidate's check: a page operation now makes it stale (M18's lane).
                            if phase == run::Phase::Validating {
                                session::log(json!({"event": "ocr-validating"}), cx);
                            }
                            if matches!(&document.ocr.status, Status::Running(p) if *p != run::Phase::Stopping && *p != phase)
                            {
                                let downloading = matches!(phase, run::Phase::Models(_));
                                if downloading
                                    != matches!(
                                        document.ocr.status,
                                        Status::Running(run::Phase::Models(_))
                                    )
                                {
                                    ocr_session::models_changed(cx);
                                }
                                document.ocr.status = Status::Running(phase);
                                cx.notify();
                            }
                        });
                        continue;
                    }
                    Event::Finished(finish) => finish,
                };
                let (mut candidate, outline) = match finish {
                    Finish::Written(candidate, outline) => (candidate, outline),
                    Finish::Cancelled => {
                        let _ = this.update(cx, |document, cx| {
                            document.finish_ocr(&run, Outcome::Cancelled, cx)
                        });
                        return;
                    }
                    // Without a copy to commit, the verdict still speaks of the admitted bytes only.
                    other => {
                        let current = if !basis.was_admitted() {
                            true
                        } else {
                            let Ok(edits) =
                                this.read_with(cx, |document, _| document.edits.clone())
                            else {
                                return;
                            };
                            // A page change made here leaves a verdict on the pages read as it is.
                            cx.background_executor()
                                .spawn(async move {
                                    edits.is_some_and(|edits| {
                                        edits.file_revision() != read || edits.ocr_holds(&basis)
                                    })
                                })
                                .await
                        };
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
                let mut placed = outline.clone();
                let mut basis = basis;
                loop {
                    Self::settled_for_ocr(&this, &handle, cx).await;
                    let next = this.update(cx, |document, cx| {
                        let (next, moved) = document.moved_basis(&basis, started)?;
                        if document.ocr.status == Status::Running(run::Phase::FinishPicture) {
                            document.ocr.status = Status::Running(run::Phase::Validating);
                            cx.notify();
                        }
                        (!handle.cancelled()).then_some((next, moved, document.key))
                    });
                    let Ok(Some((next, moved, owner))) = next else {
                        break;
                    };
                    basis = Arc::new(next);
                    let request = Request {
                        basis: basis.clone(),
                        pages: run.pages.clone(),
                        settings: run.settings.clone(),
                        owner,
                    };
                    let (read, jobs, stop) = (outline.clone(), supervisor.clone(), handle.clone());
                    let work = cx.background_executor().spawn(async move {
                        let end =
                            run::follow(&mut candidate, &read, &request, &moved, &jobs, &stop);
                        (candidate, end)
                    });
                    let followed;
                    (candidate, followed) = work.await;
                    match followed {
                        Ok(outline) => placed = outline,
                        Err(end) => {
                            let _ = this.update(cx, |document, cx| match end {
                                Some(finish) => document.end_ocr(&run, *finish, basis.revision(), cx),
                                None => document.finish_ocr(&run, Outcome::Changed, cx),
                            });
                            return;
                        }
                    }
                }
                let Ok(Some((edits, revision, during, place))) = this.update(cx, |document, cx| {
                    if handle.cancelled() {
                        document.finish_ocr(&run, Outcome::Cancelled, cx);
                        return None;
                    }
                    let edits = document.edits.clone()?;
                    let active = run.clone();
                    let during = Self::ocr_handover(cx, move |doc| {
                        doc.ocr.applying() && !doc.ocr.stopping && doc.ocr.owns(&active)
                    });
                    document.ocr.status = Status::Applying;
                    session::log(json!({"event": "ocr-applying"}), cx);
                    cx.notify();
                    let place = document
                        .work_lane(basis.file_revision.is_none() && document.directory.is_some());
                    Some((edits, document.revision.clone(), during, place))
                }) else {
                    return;
                };
                let stopped = handle.clone();
                let basis = basis.clone();
                let (cancel, committed) = files::with_reply(place, move || {
                    let applied =
                        edits.apply_ocr(&basis, &revision, candidate.path(), during, None, &|| {
                            stopped.cancelled()
                        });
                    if applied.is_ok()
                        && let Some(pages) = &mut candidate.pages
                    {
                        pages.0 = None;
                    }
                    applied
                })
                .cancellable();
                let _ = run.adoption.set(cancel);
                if handle.cancelled() {
                    cancel.cancel();
                }
                let Some(committed) = committed.await else {
                    let _ = this.update(cx, |doc, cx| doc.finish_ocr(&run, Outcome::Cancelled, cx));
                    return;
                };
                let _ = this.update(cx, |document, cx| {
                    if document.ocr.owns(&run) {
                        document.end_handover(cx, committed.is_err());
                    }
                    match committed {
                        Ok(adopted) => document.ocr_committed(&run, adopted, placed, cx),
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
                return;
            }
        })
        .detach();
        cx.notify();
        Ok(admitted)
    }

    /// Waits until no Save, page operation or open picture holds the document. A Save started during
    /// recognition may still own the side writer.
    async fn settled_for_ocr(
        this: &gpui::WeakEntity<Self>,
        handle: &run::Handle,
        cx: &mut gpui::AsyncApp,
    ) {
        while let Ok(Some((_watch, mut changes))) = this.update(cx, |doc, cx| {
            if handle.cancelled() {
                return None;
            }
            let picture = doc.edits.as_ref().is_some_and(|edits| {
                let placed = doc.placed_pictures().cloned().collect::<Vec<_>>();
                super::with_drafts(edits, &placed, &doc.review, cx)
                    .1
                    .is_some()
            });
            if picture && doc.ocr.status != Status::Running(run::Phase::FinishPicture) {
                doc.ocr.status = Status::Running(run::Phase::FinishPicture);
                cx.notify();
            }
            (doc.saving || doc.paging() || picture).then(|| {
                let (tx, rx) = futures::channel::mpsc::unbounded();
                let watch = cx.observe(&cx.entity(), move |_, _, _| {
                    let _ = tx.unbounded_send(());
                });
                (watch, rx)
            })
        }) {
            changes.next().await;
        }
    }

    /// The bytes that replaced those of `basis`, and where the pages of generation `started` went.
    /// The text is written again onto them.
    fn moved_basis(&self, basis: &OcrBasis, started: u64) -> Option<(OcrBasis, PageMap)> {
        let edits = self.edits.as_ref()?;
        if edits.file_revision() == basis.revision() {
            return None;
        }
        let moved = self.kept_since(started).ok()?;
        let next = self.ocr_basis()?;
        (next.revision() == edits.file_revision()).then_some((next, moved))
    }

    /// Answer only the worker that still owns this adoption.
    fn ocr_handover<F: FnOnce(&Self) -> bool + 'static>(
        cx: &mut Context<Self>,
        live: F,
    ) -> impl FnOnce() -> Option<DuringSave> + Send + use<F> {
        let (ask, asked) = futures::channel::oneshot::channel();
        let (send, reply) = std::sync::mpsc::channel();
        cx.spawn(async move |this, cx| {
            if asked.await.is_ok() {
                let _ = this.update(cx, |doc, cx| {
                    if live(doc)
                        && !crate::application::update::sealed(cx)
                        && let Some(edits) = doc.edits.clone()
                    {
                        let during = DuringSave::new(edits);
                        doc.handover(during.clone(), cx);
                        let _ = send.send(during);
                    }
                });
            }
        })
        .detach();
        move || {
            ask.send(()).ok()?;
            reply.recv().ok()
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
        if crate::application::update::sealed(cx) || self.busy() {
            return None;
        }
        let mut edits = self.edits.clone()?;
        edits.review = self.review.snapshot();
        let basis = self.ocr_basis()?;
        self.correction_seq += 1;
        let attempt = self.correction_seq;
        self.correcting = true;
        cx.notify();
        let revision = self.revision.clone();
        let place = self.work_lane(basis.file_revision.is_none() && self.directory.is_some());
        let during = Self::ocr_handover(cx, move |doc| doc.correction_attempt() == Some(attempt));
        let (cancel, committed) = files::with_reply(place, move || {
            let (_scratch, output) = edits.correct_ocr(&basis, &page, &correction)?;
            let adopted = edits.apply_ocr(
                &basis,
                &revision,
                &output,
                during,
                Some(edits.review.snapshot()),
                &|| false,
            )?;
            Ok::<_, crate::engine::Error>((adopted, edits.review))
        })
        .cancellable();
        self.correction = Some((attempt, cancel));
        Some(cx.spawn(async move |this, cx| {
            let Some(committed) = committed.await else {
                return Err("cancelled".into());
            };
            this.update(cx, |document, cx| {
                if document.correction_attempt() != Some(attempt) {
                    return Err("cancelled".into());
                }
                document.end_handover(cx, committed.is_err());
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

    /// Stops reading; the pages finished until now are added as one change.
    pub fn stop_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.stoppable() {
            self.ocr.stop();
            session::log(json!({"event": "ocr-stop-requested"}), cx);
            cx.notify();
        }
    }

    /// Ends the run before its result is committed. A later run goes on from its pages.
    pub fn cancel_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.active() {
            self.ocr.cancel();
            session::log(json!({"event": "ocr-cancel-requested"}), cx);
            cx.notify();
        }
    }

    pub fn correction_attempt(&self) -> Option<u64> {
        self.correction.map(|(attempt, _)| attempt)
    }

    pub fn correction_queued(&self) -> bool {
        self.correction.is_some_and(|(_, c)| c.is_queued())
    }

    pub fn cancel_correction(&mut self, cx: &mut Context<Self>) -> bool {
        let cancelled = self.correction.is_some_and(|(_, c)| c.cancel());
        if cancelled {
            self.correction = None;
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
        let revision =
            |document: &Self| (document.edits.as_ref()).map_or(1, PilotEdit::file_revision);
        let (before, read) = (content(self), revision(self));
        self.bytes_committed(adopted, cx);
        let revision = revision(self);
        let left = outline.stopped_before.iter().flatten();
        let left = left.chain(&outline.changed).copied().collect();
        self.ocr.read(read, revision, left);
        let _ = run.commit.set(Committed {
            before,
            after: content(self),
        });
        if let Some(offer) = &mut self.scan.ocr_offer {
            offer.cover(revision, outline.pages_with_text());
            // The errors name no page that a later run could be asked for: such a run covers none.
            // Pages where OCR found no text stay uncovered so the offer still stands for them;
            // if the diagnostic cap omitted any no-text page number, do not assume the rest covered.
            if outline.errors.is_empty() && !outline.has_unlisted_no_text() {
                let no_text = outline.no_text_page_set();
                let read: Vec<u32> = match &outline.read {
                    Some(read) => read.clone(),
                    None => run.pages.numbers().collect(),
                };
                offer.cover(
                    revision,
                    read.into_iter().filter(|page| !no_text.contains(page)),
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
            Finish::Failed { code, .. } if code == "file-changed" => Outcome::FileChanged,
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

    pub(in crate::workspace) fn finish_ocr(
        &mut self,
        run: &Arc<Run>,
        outcome: Outcome,
        cx: &mut Context<Self>,
    ) {
        let status = match &outcome {
            Outcome::Cancelled => "cancelled",
            Outcome::Applied { .. } => "applied",
            Outcome::NothingToDo { .. } => "nothing-to-do",
            Outcome::Changed => "changed",
            Outcome::FileChanged => "file-changed",
            Outcome::Failed { .. } => "failed",
        };
        crate::app_log::job(cx.entity_id(), "ocr", status);
        let event = if let Outcome::Failed { code, outline } = &outcome {
            let detail = if outline.errors.is_empty() {
                code.clone()
            } else {
                format!("{code}: {}", outline.errors.join("; "))
            };
            crate::app_log::error(&format!("OCR failed: {detail}"));
            format!("failed:{code}")
        } else {
            status.to_owned()
        };
        session::log(json!({"event": "ocr-finished", "outcome": event}), cx);
        self.ocr.end(run, outcome);
        if !run.handle.stopped() {
            crate::workspace::attention::job_ended(run.asked, cx);
        }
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

        document.update(cx, |doc, cx| {
            doc.correcting = true;
            assert_eq!(
                doc.start_ocr(Pages::All { count: 1 }, cx).err(),
                Some("errors.ocr.disabled"),
                "OCR must not start while a text-review Apply is writing (PR-P06)"
            );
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
        edits.remember_content(u64::MAX);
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
        let adopted = edits
            .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
            .unwrap();
        document.update(cx, |doc, cx| {
            doc.ocr.origin = ocr_session::Origin::Suggested(vec!["fra"]);
            doc.ocr.settings.languages = vec!["deu"];
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            let before = doc.edits.as_ref().unwrap().content();
            doc.ocr_committed(&run, adopted, run::Outline::default(), cx);
            let edits = doc.edits.as_ref().unwrap();
            doc.ocr.offer_languages(cx);
            assert_eq!(doc.ocr.settings.languages, ["deu"]);
            let after = edits.content();
            assert_ne!(before, after);
            assert_eq!(run.commit.get(), Some(&Committed { before, after }));
            assert!(!edits.ocr_holds(&basis), "the document moved on");
            assert!(matches!(run.outcome(), Some(Outcome::Applied { .. })));
        });
        let _ = std::fs::remove_dir_all(root);
    }

    /// Both readings read the same bytes, so only the run tells them apart.
    #[gpui::test]
    fn a_late_result_of_an_older_reading_does_not_end_the_newer_one(cx: &mut gpui::TestAppContext) {
        let (root, document) = cleaned("late-older-reading", cx);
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

    fn disk_document(
        name: &str,
        cx: &mut gpui::TestAppContext,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        gpui::Entity<SharedDocument>,
    ) {
        let root = crate::store::testing::scratch(name);
        let pdf = root.join("book.pdf");
        std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let store = crate::store::Store::open(&root.join("store")).unwrap();
        let edits = PilotEdit::new(pdf.clone(), Some(store));
        edits.remember_content(u64::MAX);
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
                Some(root.join("profile")),
                None,
                Recent::load(None, false).unwrap(),
                options,
                (800., 600.),
                cx,
            );
            cx.new(|cx| {
                let mut document = SharedDocument::new(pdf.clone(), revision, Some(edits), cx);
                document.attach_tab("tab-1");
                document
            })
        });
        (root, pdf, document)
    }

    fn wait_until_ocr_idle(document: &gpui::Entity<SharedDocument>, cx: &mut gpui::TestAppContext) {
        for _ in 0..600 {
            cx.run_until_parked();
            if !cx.read(|cx| document.read(cx).ocr.active()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("OCR run did not settle in time");
    }

    #[gpui::test]
    fn start_ocr_defers_admission_and_refuses_changed_file_without_writing(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (root, pdf, document) = disk_document("ocr-deferred-changed", cx);

        // Moving only mtime (same bytes) still pins and admits the deferred basis.
        let modified = std::fs::metadata(&pdf).unwrap().modified().unwrap();
        std::fs::File::options()
            .write(true)
            .open(&pdf)
            .unwrap()
            .set_modified(modified + Duration::from_secs(10))
            .unwrap();
        cx.read(|cx| {
            let doc = document.read(cx);
            let basis = doc.ocr_basis().unwrap();
            assert!(!basis.was_admitted());
            assert!(basis.pin(|| true).is_ok());
            assert!(basis.was_admitted());
            assert!(doc.edits.as_ref().unwrap().ocr_holds(&basis));
        });

        // Replacing the bytes refuses with FileChanged and writes nothing.
        std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(2)).unwrap();

        let run = document.update(cx, |doc, cx| {
            let run = doc.start_ocr(Pages::All { count: 1 }, cx).unwrap();
            assert!(doc.ocr.active());
            assert_eq!(doc.ocr.status, Status::Running(run::Phase::Preparing));
            assert_eq!(
                doc.start_ocr(Pages::All { count: 1 }, cx).err(),
                Some("errors.ocr.alreadyRunning")
            );
            run
        });

        wait_until_ocr_idle(&document, cx);
        assert!(matches!(run.outcome(), Some(Outcome::FileChanged)));
        cx.read(|cx| {
            let edits = document.read(cx).edits.as_ref().unwrap();
            assert!(!edits.dirty());
            assert_eq!(edits.file_revision(), 1);
        });
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    fn start_ocr_reports_no_document_when_source_was_removed(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (root, pdf, document) = disk_document("ocr-deferred-missing", cx);
        std::fs::remove_file(&pdf).unwrap();

        let run = document.update(cx, |doc, cx| {
            doc.start_ocr(Pages::All { count: 1 }, cx).unwrap()
        });

        wait_until_ocr_idle(&document, cx);
        assert!(matches!(
            run.outcome(),
            Some(Outcome::Failed { code, .. }) if code == "no-document"
        ));
        let strings = crate::shell::catalog::Strings::default();
        assert_eq!(
            ocr_session::outcome(run.outcome().unwrap(), &strings, false).0,
            strings.text("errors.ocr.noDocument")
        );
        assert!(!cx.read(|cx| document.read(cx).edits.as_ref().unwrap().dirty()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    fn start_ocr_stop_and_tab_close_cancel_while_worker_waits(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (root, _pdf, document) = disk_document("ocr-deferred-stop", cx);

        let run = document.update(cx, |doc, cx| {
            run::HOLD_UNTIL_CANCELLED.set(true);
            let run = doc.start_ocr(Pages::All { count: 1 }, cx).unwrap();
            assert!(doc.ocr.active() && doc.ocr.stoppable());
            assert_eq!(
                doc.start_ocr(Pages::All { count: 1 }, cx).err(),
                Some("errors.ocr.alreadyRunning")
            );
            doc.stop_ocr(cx);
            assert!(!doc.ocr.stoppable());
            assert!(run.handle.cancelled());
            run
        });
        wait_until_ocr_idle(&document, cx);
        assert!(matches!(run.outcome(), Some(Outcome::Cancelled)));

        let run2 = document.update(cx, |doc, cx| {
            run::HOLD_UNTIL_CANCELLED.set(true);
            let run = doc.start_ocr(Pages::All { count: 1 }, cx).unwrap();
            doc.detach_tab("tab-1", false, cx);
            assert!(run.handle.cancelled());
            run
        });
        wait_until_ocr_idle(&document, cx);
        assert!(matches!(run2.outcome(), Some(Outcome::Cancelled)));
        assert!(!cx.read(|cx| document.read(cx).edits.as_ref().unwrap().dirty()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    fn apply_correction_defers_admission_and_refuses_changed_file_while_lane_waits(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ocr::{catalog, layout, review};

        cx.executor().allow_parking();
        let (root, pdf, document) = disk_document("ocr-apply-deferred-changed", cx);
        let page = match catalog::from_evb_ocr_lines(
            1,
            &[layout::Line {
                block: 0,
                text: "Hello scan".into(),
                left: 10.0,
                right: 110.0,
                baseline: 200.0,
                size: 12.0,
                role: None,
                heading_level: None,
                paragraph_break: None,
                table_cell: None,
            }],
        ) {
            catalog::Read::Page(page) => page,
            _ => panic!("expected review page"),
        };
        document.update(cx, |doc, _| {
            let mut draft = review::Draft::new(&page);
            draft.edit(0, "Corrected scan".into(), review::Choice::Auto);
            doc.review.put(&page, draft);
        });

        let folder = pdf.parent().unwrap().to_path_buf();
        let mut guard = files::testing::Guard::new(4, Duration::from_secs(3600));
        for n in 1..=3 {
            guard.hold(folder.join(format!("{n}.pdf")));
        }

        let result = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot = result.clone();
        document.update(cx, |doc, cx| {
            let task = doc
                .apply_correction(page.clone(), json!({}), cx)
                .expect("correction starts off window thread");
            assert!(doc.correcting);
            assert!(
                doc.apply_correction(page.clone(), json!({}), cx).is_none(),
                "a second Apply is refused while one is waiting"
            );
            cx.spawn(async move |_, _| {
                *slot.lock().unwrap() = Some(task.await);
            })
            .detach();
        });
        assert_eq!(guard.waiting_count(), 1);

        // Replace the file while the correction waits on the held folder lane.
        std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(2)).unwrap();
        guard.release();

        for _ in 0..600 {
            cx.run_until_parked();
            if result.lock().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            result.lock().unwrap().as_ref(),
            Some(&Err("file-changed".to_owned()))
        );
        cx.read(|cx| {
            let doc = document.read(cx);
            assert!(!doc.correcting);
            assert!(doc.review.pending().is_some());
            assert!(!doc.edits.as_ref().unwrap().dirty());
        });
        let _ = std::fs::remove_dir_all(root);
    }
}
