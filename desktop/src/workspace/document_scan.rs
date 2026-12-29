//! The document's scan cleanup review (M21, section 11.2). Detection belongs to the shared document,
//! like its OCR run: it goes on while the workspace is closed or its tab is in the background, every
//! view shows it, and closing the document's last view stops it.
use super::{SharedDocument, session};
use crate::workspace::checkpoint::ScanCheckpoint;
use crate::{
    jobs::{self, files},
    pilot_edit::{OcrBasis, Opening, PilotEdit, Receipt},
    scan::{
        job::{self, Basis},
        output,
        preferences::{self, FileId, NotStored},
        review::{
            self, Carry, Ended, Gone, LoadState, OcrOffer, OnDisk, PendingOutput, QueuedRun,
            RunEnd, StoredChoices,
        },
        settings::{Options, PageLayout},
    },
};
use futures::{StreamExt, channel::oneshot};
use gpui::Context;
use serde_json::json;
use std::time::Duration;

const PREFS_DEBOUNCE_MS: u64 = 300;
const PREFS_RETRY_MAX: u32 = 3;
const PREFS_RETRY_BASE_MS: u64 = 500;
/// Minimum interval between scan progress UI repaints (5 Hz max). Start, phase changes,
/// completion, and stop still notify immediately with zero added delay.
pub(super) const SCAN_PROGRESS_NOTIFY_INTERVAL: Duration = Duration::from_millis(200);

/// Coalesces rapid per-page scan progress updates into bounded `ScanProgressChanged` notifications
/// while keeping `SharedDocument::scan` synchronously up to date on every event.
#[derive(Default)]
pub(super) struct ProgressThrottle {
    pending: bool,
    cooldown: Option<gpui::Task<()>>,
}

impl ProgressThrottle {
    /// Emits `ScanProgressChanged` immediately when `urgent` or outside a cooldown window;
    /// otherwise queues one flush for when the active cooldown expires.
    pub(super) fn notify(&mut self, urgent: bool, cx: &mut Context<SharedDocument>) {
        if urgent || self.cooldown.is_none() {
            self.pending = false;
            cx.emit(super::ScanProgressChanged);
            self.arm(cx);
        } else {
            self.pending = true;
        }
    }

    /// Cancels any scheduled progress flush when a job stops or settles.
    pub(super) fn clear(&mut self) {
        self.pending = false;
        self.cooldown = None;
    }

    fn arm(&mut self, cx: &mut Context<SharedDocument>) {
        self.cooldown = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(SCAN_PROGRESS_NOTIFY_INTERVAL)
                .await;
            let _ = this.update(cx, |document, cx| {
                document.scan_progress.cooldown = None;
                if std::mem::take(&mut document.scan_progress.pending)
                    && (document.scan.run.is_some() || document.scan.detecting.is_some())
                {
                    cx.emit(super::ScanProgressChanged);
                    document.scan_progress.arm(cx);
                }
            });
        }));
    }
}

enum Event {
    Progress(u32, u32),
    Done(Result<Box<job::Records>, Ended>),
}

enum Ran {
    Progress(crate::engine::Progress),
    Done(Box<Result<(PilotEdit, job::Summary, std::path::PathBuf), RunEnd>>),
}

struct PendingDocumentWrite {
    path: std::path::PathBuf,
    file: FileId,
    sha256: Option<String>,
    content: Option<Opening>,
    options: Options,
    preserved: Vec<u32>,
    stored: StoredChoices,
    seq: u64,
    pre_load: bool,
}

fn notify_order_failure(error: &std::io::Error, cx: &mut gpui::App) {
    if let Some(settings) = cx.try_global::<crate::shell::settings::Settings>() {
        let title = settings
            .active
            .strings
            .text("scanCleanup.choicesNotStored.title")
            .to_owned();
        session::add_error_notice(title, Some(error.to_string()), cx);
    }
}

fn notify_choices_not_stored(
    write_id: u64,
    path: std::path::PathBuf,
    reason: NotStored,
    cx: &mut gpui::App,
) {
    let Some(settings) = cx.try_global::<crate::shell::settings::Settings>() else {
        return;
    };
    let strings = &settings.active.strings;
    let title = strings
        .text("scanCleanup.choicesNotStored.title")
        .to_owned();
    let detail = crate::ocr::session::fill(
        strings.text(reason.detail_key()),
        &[("max", preferences::DOCUMENT_MAX_PAGES.to_string())],
    );
    session::record_scan_write_failure(write_id, path, title, detail, cx);
}

/// The interface key for why no engine could be started.
fn start_error(error: &std::io::Error) -> &'static str {
    if jobs::is_root_unavailable(error) {
        "scanCleanup.errors.temporaryFolderUnavailable"
    } else {
        "scanCleanup.errors.toolsUnavailable"
    }
}

/// The interface key for why a cleanup failed (`formatScanCleanupErrorByCode`, as far as the engine says).
fn failure(error: &crate::engine::Error, options: &Options) -> &'static str {
    if let Some(key) = crate::shell::catalog::disk_full_key(error) {
        return key;
    }
    match error.code.as_str() {
        _ if error.message.contains("Cannot omit form answers") => {
            "scanCleanup.errors.omittedAnswers"
        }
        "stale" => "scanCleanup.errors.detectionResultsUnavailable",
        "io" => "scanCleanup.errors.io",
        "exited" | "panic" => "scanCleanup.errors.panic",
        _ if options.skip_blank_pages
            && !options.preserve_original_quality
            && error.message == "Scan cleanup produced no output pages" =>
        {
            "scanCleanup.runDisabled.allBlank"
        }
        "encrypted" => "scanCleanup.errors.encrypted",
        "needs-password" => "scanCleanup.errors.needsPassword",
        "too-large" => "scanCleanup.errors.tooLarge",
        "corrupt-xref" => "scanCleanup.errors.corruptXref",
        "damaged-image" => "scanCleanup.errors.damagedImage",
        "unsupported-filter" => "scanCleanup.errors.unsupportedFilter",
        "no-pages" => "errors.file.noPages",
        "invalid-request" => "scanCleanup.errors.invalidRequest",
        "timeout" => "scanCleanup.errors.timeout",
        _ => "scanCleanup.errors.nativeFailure",
    }
}

/// The engine's own words, when they say which page failed and why.
fn failure_detail(error: &crate::engine::Error) -> Option<String> {
    (error.message.starts_with("Page ")).then(|| error.message.chars().take(240).collect())
}

fn store_failure_key(error: &crate::engine::Error) -> &'static str {
    crate::shell::catalog::disk_full_key(error).unwrap_or("scanCleanup.errors.io")
}

impl SharedDocument {
    /// The first visible pane with settled records starts work for all panes.
    pub(crate) fn prepare_scan(
        &mut self,
        records: std::sync::Arc<job::Records>,
        boxes: &[crate::layout::PageBox],
        cx: &mut Context<Self>,
    ) {
        let Some(edits) = self.edits.as_ref() else {
            return;
        };
        if self.scan_views.is_empty()
            || self.scan.loading()
            || self.scan.run.is_some()
            || self.scan.has_queued_run()
            || self.scan.output.is_some()
            || self.scan.preparation.as_ref().is_some_and(|p| {
                p.matches(
                    self.generation,
                    edits.content(),
                    &records,
                    &self.scan.options,
                )
            })
        {
            return;
        }
        let Some((basis, lease)) = self.scan_basis() else {
            return;
        };
        let Ok(supervisor) = jobs::app() else { return };
        let profile = session::profile(cx);
        let owner = self.key;
        let output_edits = edits.output_edits(boxes.into());
        let mut options = self.scan.options.clone();
        let (book_tx, book) = std::sync::mpsc::channel();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let stop = jobs::Stop::default();
        let run = stop.run();
        let correction = self
            .scan
            .correction
            .take()
            .filter(|&n| records.pages.len() > 1 && !options.page_ref(n).excluded);
        self.scan.preparation = Some(review::Preparation {
            stop: stop.clone(),
            generation: self.generation,
            content: edits.content(),
            options: options.clone(),
            records: records.clone(),
            shown: None,
            book: Some(book),
        });
        review::Review::measure_folds(&mut options, &records);
        let place = self.work_lane(basis.file_revision.is_none());
        files::run_detached(place, cx.background_executor(), move || {
            let _hold = lease;
            let temp = jobs::root();
            let free = |path: &std::path::Path| {
                crate::store::installed::available_space(path).unwrap_or(0)
            };
            let mut left = (free(profile.as_deref().unwrap_or(&temp)).min(free(&temp)) / 10)
                .min(1 << 30)
                .saturating_sub(65536);
            let mut book_tx = Some(book_tx);
            for page in correction.map(Some).into_iter().chain([None]) {
                if stop.stopped() || left == 0 {
                    break;
                }
                let selection = page.map(|n| [n]);
                let Ok(mut cleaned) = job::convert(
                    &supervisor,
                    owner,
                    job::Cleanup {
                        storage: jobs::Storage::Browsing(profile.clone(), left),
                        basis: &basis,
                        output_edits: Some(&output_edits),
                        options: &options,
                        records: &records,
                        pages: selection.as_ref().map(|p| p.as_slice()),
                    },
                    &stop,
                    &mut |_| {},
                ) else {
                    continue;
                };
                let path = cleaned.output.path.clone();
                let pages = std::mem::take(&mut cleaned.pages);
                let size_review = cleaned.size_review.take();
                let corrected = if page.is_some() {
                    left = left.saturating_sub(path.metadata().map_or(left, |m| m.len() + 4096));
                    Some(cleaned)
                } else {
                    if book_tx.take().unwrap().send(cleaned).is_err() {
                        return;
                    }
                    None
                };
                if stop.stopped() {
                    break;
                }
                if let Ok(opened) =
                    crate::viewport::Opened::open(path, None, Default::default(), None)
                {
                    let _ = tx.unbounded_send(review::Proof {
                        opened,
                        pages,
                        corrected,
                        size_review,
                    });
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(mut proof) = rx.next().await {
                let _ = this.update(cx, |document, cx| {
                    if let Some(active) = document
                        .scan
                        .preparation
                        .as_mut()
                        .filter(|p| p.stop.run() == run)
                    {
                        let size_review = proof.size_review.take();
                        let generation = active.generation;
                        active.shown = Some(proof);
                        if let Some(review) = size_review {
                            let signature = job::matched_size_signature(&document.scan.options);
                            document
                                .scan
                                .record_matched_size_review(generation, signature, review);
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Starts cleanup of every page, or of `pages`, with the review's records. If detection has not
    /// finished for the current document bytes and choices yet, queues the cleanup and ensures
    /// detection runs so cleanup starts automatically once detection settles (PR-S04). Its output
    /// opens as a new unsaved document (D28: a store document Save As writes, not a file in a
    /// generated-output folder); this document's bytes are never touched. Returns the error key on
    /// refusal.
    pub fn start_scan_run(
        &mut self,
        pages: Option<Vec<u32>>,
        page_boxes: std::sync::Arc<[crate::layout::PageBox]>,
        source: gpui::WeakEntity<crate::viewport::Viewer>,
        shown_revision: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if crate::application::update::sealed(cx) {
            return Err("updates.restartingStatus");
        }
        if self.scan.run.is_some() || self.scan.has_queued_run() {
            return Err("scanCleanup.errors.alreadyRunning");
        }
        if self.pending_scan.is_some() || self.scan.loading() {
            return Err("scanCleanup.runDisabled.loadingChoices");
        }
        let total_pages = page_boxes.len() as u32;
        let (basis, lease) = self.scan_basis().ok_or("scanCleanup.noDocument")?;
        if let (Some(shown), Some(current)) = (shown_revision, basis.file_revision.as_deref())
            && shown != current
        {
            return Err("scanCleanup.documentChangedBeforeRun");
        }
        let edits = self.edits.clone().ok_or("scanCleanup.noDocument")?;
        let output_edits = edits.output_edits(page_boxes);
        let supervisor = jobs::app().map_err(|error| {
            crate::app_log::error(&format!(
                "cannot start scan cleanup (job supervisor): {error}"
            ));
            start_error(&error)
        })?;
        let options = self.scan.options.clone();
        let serial = self.scan.admit_run();
        let Some(records) = self.scan.records_for(self.generation, &options).cloned() else {
            self.scan.retry();
            self.scan.queue_run(QueuedRun {
                serial,
                pages: pages.clone(),
                source,
                options,
                basis,
                lease,
                output_edits,
                edits,
            });
            self.ensure_scan_detection(total_pages, cx);
            if self.scan.detecting.is_none() {
                crate::app_log::job(cx.entity_id(), "scan-run", "no-detection");
                self.scan.cancel_queued_run();
                return Err("scanCleanup.detectAll.evidenceMissing");
            }
            crate::app_log::job(cx.entity_id(), "scan-run", "queued");
            session::log(
                json!({"event": "scan-run-queued", "partial": pages.is_some(),
                    "pages": pages.as_ref().map_or(total_pages, |p| p.len() as u32)}),
                cx,
            );
            cx.notify();
            return Ok(());
        };
        self.launch_scan_run(
            serial,
            pages,
            source,
            options,
            basis,
            lease,
            output_edits,
            edits,
            records,
            supervisor,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_scan_run(
        &mut self,
        serial: u64,
        pages: Option<Vec<u32>>,
        source: gpui::WeakEntity<crate::viewport::Viewer>,
        mut options: Options,
        basis: Basis,
        lease: OcrBasis,
        output_edits: crate::pilot_edit::OutputEdits,
        edits: PilotEdit,
        records: std::sync::Arc<job::Records>,
        supervisor: jobs::Supervisor,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if !records.fits(&basis, &options) {
            return Err("scanCleanup.documentChangedBeforeRun");
        }
        let page_count = records.pages.len() as u32;
        let run_pages: Vec<u32> = match &pages {
            Some(subset) => subset
                .iter()
                .copied()
                .filter(|&p| p >= 1 && p <= page_count && !options.page(p).excluded)
                .collect(),
            None => (1..=page_count)
                .filter(|&p| !options.page(p).excluded)
                .collect(),
        };
        // Interrupt the lower-priority attempt before claiming its slot. The
        // sender closes only after the worker releases the checkpoint lock.
        let book = self.scan.preparation.as_mut().and_then(|p| {
            if pages.is_none() && p.matches(basis.generation, edits.content(), &records, &options) {
                p.stop.interrupt(true);
                p.book.take()
            } else {
                p.stop.stop();
                None
            }
        });
        review::Review::measure_folds(&mut options, &records);
        let partial = pages.is_some();
        let total = run_pages.len() as u32;
        let profile = session::profile(cx);
        let name = output::path(&self.destination(), partial);
        let running = self
            .scan
            .begin_admitted_run(serial, run_pages, options.clone());
        let stop = running.stop.clone();
        let generation = basis.generation;
        let owner = self.key;
        crate::app_log::job(cx.entity_id(), "scan-run", "started");
        session::log(
            json!({"event": "scan-run-started", "pages": total, "partial": partial}),
            cx,
        );
        let place = self.work_lane(basis.file_revision.is_none());
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let (cancel, done) = files::run(place, cx.background_executor(), move || {
            crate::store::drill::delay_at("scan-run");
            let progress = tx.clone();
            let id = format!("finished-{}", crate::store::fsio::random_uuid());
            let action = json!({"id":id,"kind":"scan-convert","name":name,"revision":basis.file_revision,
                "generation":generation,"copyOf":basis.copy_of,"partial":partial});
            let ready = book.and_then(|rx| rx.recv_timeout(Duration::from_secs(30)).ok());
            let cleaned = if let Some(ready) = ready {
                if stop.stopped() {
                    Err(None)
                } else if basis.file_revision.as_ref().is_some_and(|revision|
                    crate::engine::file_revision(&basis.input).as_ref().ok() != Some(revision)) {
                    Err(Some(crate::engine::Error::new("stale", "the scan changed")))
                } else {
                    if profile.is_some() && let Err(error) = ready.output.request_scan(&action) {
                        crate::app_log::error(&format!("scan result receipt: {error}"));
                    }
                    Ok(ready)
                }
            } else {
                job::convert(
                    &supervisor,
                    owner,
                    job::Cleanup {
                        storage: profile.map_or(jobs::Storage::Resume, |root| jobs::Storage::Result(root, action)),
                        basis: &basis,
                        output_edits: Some(&output_edits),
                        options: &options,
                        records: &records,
                        pages: pages.as_deref(),
                    },
                    &stop,
                    &mut |update| {
                        let _ = progress.unbounded_send(Ran::Progress(update));
                    },
                )
            };
            drop(lease);
            let result = match cleaned {
                Ok(mut cleaned) => {
                    if let Err(error) = cleaned.output.validated(json!(cleaned.summary)) {
                        crate::app_log::error(&format!("scan result receipt: {error}"));
                    }
                    edits.adopt_scan(name.clone(), &cleaned.output, id).map(|made| {
                        (made, cleaned.summary, name)
                    }).map_err(|error| {
                        cleaned.output.release_waiting();
                        crate::app_log::error(&format!("cannot store scan cleanup output: {error}"));
                        RunEnd::Failed(store_failure_key(&error), None)
                    })
                }
                Err(None) => Err(RunEnd::Stopped),
                Err(Some(error)) => {
                    crate::app_log::error(&format!(
                        "scan cleanup failed: [{}] {}",
                        error.code, error.message
                    ));
                    Err(RunEnd::Failed(
                        failure(&error, &options),
                        failure_detail(&error),
                    ))
                }
            };
            let _ = tx.unbounded_send(Ran::Done(Box::new(result)));
        })
        .cancellable();
        self.scan_run = Some(cancel);
        cx.spawn(async move |this, cx| {
            let _done = done;
            let mut had_progress = false;
            while let Some(first) = rx.next().await {
                let mut events = vec![first];
                while let Ok(next) = rx.try_recv() {
                    events.push(next);
                }
                let mut ended = false;
                let updated = this.update(cx, |document, cx| {
                    let mut changed = false;
                    let mut urgent = false;
                    let mut done_result = None;
                    for event in events {
                        match event {
                            Ran::Progress(progress) => {
                                let (step_changed, step_urgent) = document.apply_scan_run_progress(
                                    serial,
                                    &progress,
                                    &mut had_progress,
                                );
                                changed |= step_changed;
                                urgent |= step_urgent;
                            }
                            Ran::Done(result) => {
                                done_result = Some(result);
                                break;
                            }
                        }
                    }
                    if let Some(result) = done_result {
                        ended = true;
                        document.end_scan_run(
                            serial,
                            generation,
                            *result,
                            partial,
                            source.clone(),
                            cx,
                        );
                    } else if changed {
                        document.scan_progress.notify(urgent, cx);
                    }
                });
                if updated.is_err() || ended {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
        Ok(())
    }

    /// Applies one cleanup progress update to `self.scan` and reports `(changed, urgent)`.
    /// First progress, phase changes, and reaching the final page are urgent so the bar never lags
    /// on transitions.
    pub(crate) fn apply_scan_run_progress(
        &mut self,
        serial: u64,
        progress: &crate::engine::Progress,
        had_progress: &mut bool,
    ) -> (bool, bool) {
        let prev_phase = self
            .scan
            .run
            .as_ref()
            .filter(|run| run.serial == serial)
            .map(|run| (run.copying(), run.converts()));
        if !self.scan.run_progress(serial, progress) {
            return (false, false);
        }
        let now_phase = self
            .scan
            .run
            .as_ref()
            .filter(|run| run.serial == serial)
            .map(|run| (run.copying(), run.converts()));
        let phase_changed = prev_phase != now_phase;
        let reached_end = progress.total > 0 && progress.completed >= progress.total;
        let urgent = !*had_progress || phase_changed || reached_end;
        *had_progress = true;
        (true, urgent)
    }

    /// Applies one detection progress update to `self.scan` and reports `(changed, urgent)`.
    pub(crate) fn apply_scan_detect_progress(
        &mut self,
        serial: u64,
        done: u32,
        total: u32,
        had_progress: &mut bool,
    ) -> (bool, bool) {
        if !self.scan.progress(serial, done, total) {
            return (false, false);
        }
        let reached_end = total > 0 && done >= total;
        let urgent = !*had_progress || reached_end;
        *had_progress = true;
        (true, urgent)
    }

    /// Notifies scan progress subscribers through the shared throttle (used by tests to drive the
    /// exact production path without spawning an engine process).
    #[cfg(test)]
    pub(crate) fn notify_scan_progress_for_test(&mut self, urgent: bool, cx: &mut Context<Self>) {
        self.scan_progress.notify(urgent, cx);
    }

    #[cfg(test)]
    pub(crate) fn clear_scan_progress_for_test(&mut self) {
        self.scan_progress.clear();
    }

    pub(crate) fn end_scan_run(
        &mut self,
        serial: u64,
        generation: u64,
        result: Result<(PilotEdit, job::Summary, std::path::PathBuf), RunEnd>,
        partial: bool,
        source: gpui::WeakEntity<crate::viewport::Viewer>,
        cx: &mut Context<Self>,
    ) {
        if result.is_err() {
            session::finished::refresh(cx);
        }
        let mut outcome = match &result {
            Ok((_, summary, _)) => json!({"outcome": "opened", "input": summary.input_pages,
                "output": summary.output_pages, "spreads": summary.spreads_split,
                "tagsRemoved": summary.accessibility_tags_removed == Some(true)}),
            Err(RunEnd::Stopped) => json!({"outcome": "stopped"}),
            Err(RunEnd::Failed(code, _)) => json!({"outcome": "failed", "code": code}),
            Err(RunEnd::Opened(_)) => json!({"outcome": "opened"}),
        };
        let (end, made) = match result {
            Ok((made, summary, name)) => {
                (RunEnd::Opened(summary.clone()), Some((made, name, summary)))
            }
            Err(end) => (end, None),
        };
        // Pages changed since the run read them no longer tell what it cleaned.
        let run = self.scan.run.as_ref();
        let cleaned = run
            .filter(|_| generation == self.generation)
            .map(|run| run.pages.clone())
            .unwrap_or_default();
        let kept_half = run.is_some_and(|run| {
            run.pages.iter().any(|&page| {
                matches!(
                    run.options.page(page).layout_override,
                    PageLayout::KeepLeft | PageLayout::KeepRight
                )
            })
        });
        if !self.scan.end_run(serial, end) {
            // The original run no longer owns a pane. Its committed document
            // remains available through normal unsaved-document recovery.
            return;
        }
        crate::app_log::job(
            cx.entity_id(),
            "scan-run",
            match &self.scan.ran {
                Some(RunEnd::Opened(_)) => "opened",
                Some(RunEnd::Stopped) => "stopped",
                Some(RunEnd::Failed(..)) => "failed",
                None => "cleared",
            },
        );
        self.scan_run = None;
        self.scan_progress.clear();
        outcome["event"] = "scan-run-finished".into();
        session::log(outcome, cx);
        if let Some((made, name, summary)) = made {
            let document = super::recovered(name, made, Default::default(), cx);
            let from_text = source
                .upgrade()
                .is_some_and(|viewer| viewer.read(cx).shows_text_on(&cleaned));
            document.update(cx, |doc, _| {
                doc.scan_result(summary, partial, !from_text || kept_half);
            });
            self.scan.output = Some(PendingOutput { source, document });
        }
        cx.notify();
    }

    // A recovery receipt knows about omitted text and split pages even
    // when the original viewer is gone.
    pub(crate) fn scan_result(&mut self, summary: job::Summary, partial: bool, offer_ocr: bool) {
        let offers_ocr = offer_ocr
            || summary.spreads_split > 0
            || summary.offcuts_discarded > 0
            || summary
                .source_text_omission
                .as_ref()
                .is_some_and(|o| o.count > 0);
        self.scan.made = Some(summary);
        self.scan.made_partial = partial;
        self.scan.ocr_offer = offers_ocr
            .then(|| OcrOffer::new(self.edits.as_ref().map_or(1, PilotEdit::file_revision)));
    }

    pub fn stop_scan_run(&mut self, cx: &mut Context<Self>) {
        if let Some(serial) = self.scan.run.as_ref().map(|run| run.serial) {
            self.scan.stop_run();
            self.scan_progress.clear();
            crate::app_log::job(cx.entity_id(), "scan-run", "stop-requested");
            session::log(json!({"event": "scan-run-stop-requested"}), cx);
            if self.scan_run.take().is_some_and(|c| c.cancel()) {
                self.scan.end_run(serial, RunEnd::Stopped);
                crate::app_log::job(cx.entity_id(), "scan-run", "stopped");
                let done = json!({"event": "scan-run-finished", "outcome": "stopped"});
                session::log(done, cx);
            }
            cx.notify();
        } else if self.scan.cancel_queued_run() {
            self.scan.set_ran(RunEnd::Stopped);
            self.scan_progress.clear();
            crate::app_log::job(cx.entity_id(), "scan-run", "queue-cancelled");
            session::log(
                json!({"event": "scan-run-stop-requested", "queued": true}),
                cx,
            );
            cx.notify();
        }
    }

    /// The bytes a scan job reads now, with the lease that keeps them while it runs.
    pub fn scan_basis(&self) -> Option<(Basis, OcrBasis)> {
        let read = self.edits.as_ref()?.ocr_basis().ok()?;
        Some((
            Basis {
                input: read.input.clone(),
                file_revision: read.file_revision.clone(),
                generation: self.generation,
                copy_of: (read.expected == Some(1) && !self.revision.is_empty())
                    .then(|| self.revision.clone()),
            },
            read,
        ))
    }

    /// Starts detection when the review has no records for the bytes the views show and its choices.
    pub fn ensure_scan_detection(&mut self, pages: u32, cx: &mut Context<Self>) {
        if self.pending_scan.is_some() || !self.scan.wants_detection(self.generation) {
            return;
        }
        let Some((basis, lease)) = self.scan_basis() else {
            return;
        };
        let Ok(supervisor) = jobs::app() else {
            return;
        };
        let source = self.scan.on_disk.as_ref().and_then(|disk| {
            if self.protected
                || disk.generation != basis.generation
                || basis.file_revision.is_none()
            {
                return None;
            }
            Some(job::DetectionSource {
                profile: session::profile(cx)?,
                count: pages,
                file: disk.file.clone(),
                sha256: disk.sha256.clone(),
            })
        });
        let options = self.scan.detection_options(self.generation).clone();
        let detecting = self.scan.begin(basis.clone(), pages);
        let (serial, stop) = (detecting.serial, detecting.stop.clone());
        let owner = self.key;
        crate::app_log::interaction(|| crate::app_log::Event::Detection {
            doc: cx.entity_id().as_u64(),
            serial,
            status: if self.scan.has_queued_run() {
                "started-for-cleanup"
            } else {
                "started-for-review"
            },
            done: Some(0),
            total: Some(pages),
        });
        session::log(json!({"event": "scan-detect-started", "pages": pages}), cx);
        let place = self.work_lane(basis.file_revision.is_none());
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        files::run_detached(place, cx.background_executor(), move || {
            // A drill holds detection here so a lane can stop it before the engine starts.
            crate::store::drill::delay_at("scan-detection");
            let progress = tx.clone();
            let result = job::detect(
                &supervisor,
                owner,
                basis,
                &options,
                &stop,
                source,
                &mut |d, t| {
                    let _ = progress.unbounded_send(Event::Progress(d, t));
                },
            );
            // The lease keeps the bytes until the engine is done with them.
            drop(lease);
            let result = match result {
                Ok(records) => Ok(Box::new(records)),
                Err(_) if stop.stopped() => Err(Ended::Stopped),
                Err(None) => Err(Ended::Stopped),
                Err(Some(error)) => Err(Ended::Failed(error.code)),
            };
            let _ = tx.unbounded_send(Event::Done(result));
        });
        cx.spawn(async move |this, cx| {
            let mut had_progress = false;
            while let Some(first) = rx.next().await {
                let mut events = vec![first];
                while let Ok(next) = rx.try_recv() {
                    events.push(next);
                }
                let mut ended = false;
                let updated = this.update(cx, |document, cx| {
                    let mut changed = false;
                    let mut urgent = false;
                    let mut done_result = None;
                    for event in events {
                        match event {
                            Event::Progress(done, total) => {
                                let (step_changed, step_urgent) = document
                                    .apply_scan_detect_progress(
                                        serial,
                                        done,
                                        total,
                                        &mut had_progress,
                                    );
                                if step_changed && (step_urgent || done <= 1) {
                                    crate::app_log::interaction(|| {
                                        crate::app_log::Event::Detection {
                                            doc: cx.entity_id().as_u64(),
                                            serial,
                                            status: "progress",
                                            done: Some(done),
                                            total: Some(total),
                                        }
                                    });
                                }
                                changed |= step_changed;
                                urgent |= step_urgent;
                            }
                            Event::Done(result) => {
                                done_result = Some(result);
                                break;
                            }
                        }
                    }
                    if let Some(result) = done_result {
                        ended = true;
                        if document.finish_scan_detection(serial, result.map(|r| *r), cx) {
                            document.scan_progress.clear();
                            cx.notify();
                        }
                    } else if changed {
                        document.scan_progress.notify(urgent, cx);
                    }
                });
                if updated.is_err() || ended {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn finish_scan_detection(
        &mut self,
        serial: u64,
        result: Result<job::Records, Ended>,
        cx: &mut Context<Self>,
    ) -> bool {
        enum DetectionOutcome {
            Ready,
            Stopped,
            Failed,
        }
        let (outcome_label, outcome_kind) = match &result {
            Ok(_) => ("ready".to_owned(), DetectionOutcome::Ready),
            Err(Ended::Stopped) => ("stopped".to_owned(), DetectionOutcome::Stopped),
            Err(Ended::Failed(code)) => (format!("failed:{code}"), DetectionOutcome::Failed),
        };
        let measured = result.as_ref().map_or(0, |records| records.pages.len());
        let settled = self.scan.settle(serial, result);
        crate::app_log::interaction(|| crate::app_log::Event::Detection {
            doc: cx.entity_id().as_u64(),
            serial,
            status: match outcome_kind {
                _ if !settled => "stale",
                DetectionOutcome::Ready => "ready",
                DetectionOutcome::Stopped => "stopped",
                DetectionOutcome::Failed => "failed",
            },
            done: None,
            total: None,
        });
        session::log(
            json!({"event": "scan-detect-finished", "outcome": outcome_label,
                "current": settled}),
            cx,
        );
        if settled && let Some(queued) = self.scan.queued_run.take() {
            if queued.basis.generation != self.generation {
                crate::app_log::job(cx.entity_id(), "scan-run", "queue-stale");
                self.scan
                    .set_ran(RunEnd::Failed("scanCleanup.documentChangedBeforeRun", None));
            } else {
                match outcome_kind {
                    DetectionOutcome::Ready => {
                        let launched = (|| -> Result<(), &'static str> {
                            if let Some(expected) = queued.basis.file_revision.as_deref()
                                && crate::engine::file_revision(&queued.basis.input)
                                    .as_deref()
                                    .ok()
                                    != Some(expected)
                            {
                                return Err("scanCleanup.documentChangedBeforeRun");
                            }
                            let supervisor = jobs::app().map_err(|error| {
                                crate::app_log::error(&format!(
                                    "cannot start queued scan cleanup (job supervisor): {error}"
                                ));
                                start_error(&error)
                            })?;
                            let records = self
                                .scan
                                .records_for(queued.basis.generation, &queued.options)
                                .cloned()
                                .ok_or("scanCleanup.detectAll.evidenceMissing")?;
                            self.launch_scan_run(
                                queued.serial,
                                queued.pages,
                                queued.source,
                                queued.options,
                                queued.basis,
                                queued.lease,
                                queued.output_edits,
                                queued.edits,
                                records,
                                supervisor,
                                cx,
                            )
                        })();
                        if let Err(key) = launched {
                            crate::app_log::job(cx.entity_id(), "scan-run", "queue-failed");
                            self.scan.set_ran(RunEnd::Failed(key, None));
                        }
                    }
                    DetectionOutcome::Stopped => {
                        crate::app_log::job(cx.entity_id(), "scan-run", "queue-cancelled");
                        self.scan.set_ran(RunEnd::Stopped);
                    }
                    DetectionOutcome::Failed => {
                        crate::app_log::job(cx.entity_id(), "scan-run", "detection-failed");
                        self.scan
                            .set_ran(RunEnd::Failed("scanCleanup.detectAll.failed", None));
                    }
                }
            }
        }
        // It may have measured the settings of a queued run; the review's own may differ by now.
        if settled && measured > 0 {
            self.ensure_scan_detection(measured as u32, cx);
        }
        settled
    }

    pub fn stop_scan_detection(&mut self, cx: &mut Context<Self>) {
        if self.scan.detecting.is_some() {
            self.scan.stop();
            self.scan_progress.clear();
            crate::app_log::job(cx.entity_id(), "scan-detect", "stop-requested");
            session::log(json!({"event": "scan-detect-stop-requested"}), cx);
            cx.notify();
        }
    }

    /// A workspace of `view` shows the review from now on.
    pub fn enter_scan(
        &mut self,
        view: gpui::WeakEntity<crate::viewport::Viewer>,
        pages: u32,
        cx: &mut Context<Self>,
    ) {
        self.scan_views.retain(|shown| *shown != view);
        self.scan_views.push(view);
        self.scan.enter();
        self.open_scan(pages, cx);
    }

    /// The workspace of `view` closed, or the view let the document go. After the last one the
    /// detection stops, unless a cleanup waits for it.
    pub fn leave_scan(
        &mut self,
        view: &gpui::WeakEntity<crate::viewport::Viewer>,
        cx: &mut Context<Self>,
    ) {
        self.scan_views
            .retain(|shown| shown != view && shown.upgrade().is_some());
        if self.scan_views.is_empty() && self.scan.leave() {
            crate::app_log::job(cx.entity_id(), "scan-detect", "left");
            session::log(json!({"event": "scan-detect-left"}), cx);
            cx.notify();
        }
    }

    fn decode_scan(text: &str, base: Options) -> Option<Options> {
        preferences::Saved::pages(&serde_json::from_str(text).ok()?, base)
    }

    pub fn scan_checkpoint(&self) -> Option<ScanCheckpoint> {
        if let Some(pending) = &self.pending_scan {
            return Some(pending.clone());
        }
        let pages = self.scan.checkpoint()?;
        let identity = match &self.working {
            Some(lease) => lease.path.to_str()?.to_owned(),
            None => self.scan.on_disk.as_ref()?.checkpoint_sha256.clone()?,
        };
        Some((identity, pages))
    }

    pub fn start_scan_review(&mut self, data: Option<ScanCheckpoint>, revision: &str) {
        self.scan_review = crate::workspace::model::new_id("review");
        self.scan.clear_page_choices();
        self.scan.options = Options::default();
        self.pending_scan = data;
        if let Some(lease) = &self.working {
            if let Some((path, text)) = self.pending_scan.take()
                && lease.path == std::path::Path::new(&path)
            {
                self.scan.options =
                    Self::decode_scan(&text, Options::default()).unwrap_or_default();
            }
        } else if self.scan.on_disk.is_none()
            && let Some(grant) = &self.grant
        {
            self.scan.on_disk = Some(OnDisk::new(
                self.generation,
                FileId {
                    revision: revision.to_owned(),
                    version: Some(grant.version().to_owned()),
                },
            ));
        }
    }

    /// Reads document settings and the choices of this open review once
    /// (`scan-cleanup-settings.json`), then starts detection: a workspace opened for the first time
    /// does not measure under defaults it is about to replace. Edits made while loading are merged
    /// into what is read, and no write happens until the load succeeds (PR-S03).
    pub fn open_scan(&mut self, pages: u32, cx: &mut Context<Self>) {
        match self.scan.load_state {
            LoadState::Loaded => {
                self.ensure_scan_detection(pages, cx);
                return;
            }
            LoadState::Loading => return,
            LoadState::Unloaded | LoadState::Failed => {
                crate::app_log::job(cx.entity_id(), "scan-settings", "loading");
                self.scan.load_state = LoadState::Loading;
            }
        }
        self.read_choices(pages, cx);
    }

    /// Reads what is stored for the file of now and puts it below the choices on screen.
    fn read_choices(&mut self, pages: u32, cx: &mut Context<Self>) {
        let profile = session::profile(cx);
        // The choices belong to the file, also when unsaved changes of it are open.
        let on_disk = self.scan.on_disk.clone();
        let reading = on_disk
            .as_ref()
            .map(|file| (file.generation, file.file.revision.clone()));
        let generation = on_disk
            .as_ref()
            .filter(|_| self.lease().is_some())
            .map_or(self.generation, |file| file.generation);
        let file = self.destination();
        // A tab of the same file that just closed may still be storing its choices.
        let storing = session::scan_writes(Some(&file), cx);
        let witness = self.opening_witness.clone();
        let content = on_disk
            .as_ref()
            .and_then(|d| d.file.version.as_deref())
            .and_then(|v| self.edits.as_ref()?.opening(v));
        let bytes = self.view_path();
        // The lease keeps the bytes until they are hashed.
        let lease = self.lease();
        let place = self.work_lane(on_disk.is_none() && lease.is_some());
        let current_review = self.scan_review.clone();
        let review = current_review.clone();
        let verifying = self.pending_scan.is_some();
        let opened = self.edits.as_ref().map(|edits| edits.opened_sha256(true));
        let read = move || {
            let now = preferences::now_ms();
            let saved = profile
                .map(|profile| preferences::load(&profile, now))
                .transpose()?;
            let found = saved.as_ref().and_then(|saved| {
                let (file, sha256) = match &on_disk {
                    Some(known) => {
                        let sha256 = known.sha256.as_ref();
                        let (file, sha256) = preferences::hash_unchanged(
                            &file,
                            &known.file,
                            sha256,
                            content.as_ref(),
                        )?;
                        (Some(file), sha256)
                    }
                    // A working checkpoint already has its immutable lease path.
                    // Only a stored document entry can use the hash here.
                    None if !saved.has_documents() => return None,
                    None => (None, crate::preview_cache::hash_file(&bytes).ok()?),
                };
                let own = saved.review_options(&sha256, &review);
                Some((own, file.map(|file| (file, sha256))))
            });
            drop(lease);
            let (own, found) = found.unzip();
            let found = found.flatten();
            let mut verified = None;
            if verifying || found.is_some() {
                // A stable, readable replacement releases Retry. Its digest alone can never
                // authorize choices for the view that still holds the previous file.
                let digest = if let Some((_, digest)) = &found {
                    digest.clone()
                } else {
                    let now = FileId::of(&file);
                    if now.is_none() || on_disk.as_ref().map(|disk| &disk.file) == now.as_ref() {
                        return Err(std::io::Error::other("could not verify scan review source"));
                    }
                    let digest = crate::preview_cache::hash_file(&file)?;
                    if FileId::of(&file) != now {
                        return Err(std::io::Error::other(
                            "scan source changed during verification",
                        ));
                    }
                    digest
                };
                if let Some(disk) = &on_disk {
                    let held = disk
                        .checkpoint_sha256
                        .clone()
                        .or_else(|| opened?(&disk.file.revision));
                    verified = held.filter(|hash| *hash == digest);
                }
            }
            let hashed = on_disk.map(|known| (known.file.revision, found));
            let general = saved.map(|saved| saved.preferences);
            Ok::<_, std::io::Error>((general, own.flatten(), hashed, verified))
        };
        cx.spawn(async move |this, cx| {
            if let Some(storing) = storing {
                storing.await;
            }
            // Finish the opening proof before the one read that identifies this review.
            if let Some(witness) = witness {
                let _ = witness.await;
            }
            let read = files::run(place, cx.background_executor(), read).await;
            let _ = this.update(cx, |document, cx| {
                if document.scan_review != current_review {
                    return;
                }
                // A Save replaced the file meanwhile and takes its choices along: read them there.
                let now = document
                    .scan
                    .on_disk
                    .as_ref()
                    .map(|file| (file.generation, &file.file.revision));
                if reading
                    .as_ref()
                    .map(|(generation, revision)| (*generation, revision))
                    != now
                {
                    // Keep a flush's general comparison base across the replacement read.
                    document.read_choices(pages, cx);
                    return;
                }
                let due = document.scan.choices_due.take();
                if due.is_none() && document.scan.load_state != LoadState::Loading {
                    return;
                }
                let read = read.map(|(general, mut own, hashed, verified)| {
                    if let Some((hash, text)) = document.pending_scan.take() {
                        if verified.as_ref() == Some(&hash) {
                            let base = own.or_else(|| general.clone()).unwrap_or_default();
                            own = Self::decode_scan(&text, base);
                        } else {
                            crate::app_log::job(
                                cx.entity_id(),
                                "scan-settings",
                                "checkpoint-file-changed",
                            );
                        }
                    }
                    let mut original = None;
                    if let Some((revision, found)) = hashed {
                        if let Some(on_disk) = &mut document.scan.on_disk {
                            on_disk.checkpoint_sha256 = verified.clone();
                            if found.is_some() {
                                original = std::mem::take(&mut on_disk.before_edits).get().cloned();
                            }
                            let loaded_on_disk = original
                                .as_ref()
                                .map(|(options, _)| options.clone())
                                .or_else(|| own.clone())
                                .or_else(|| general.clone());
                            match (&due, loaded_on_disk) {
                                (Some(base), Some(loaded)) => {
                                    on_disk.stored.rebase_loaded(base.clone(), loaded);
                                }
                                (None, base) => on_disk.stored.set_base(base),
                                (Some(_), None) => {}
                            }
                        }
                        if verifying && let Some(disk) = &mut document.scan.on_disk {
                            disk.sha256 = verified;
                        } else {
                            document.know_file_hash(&revision, found);
                        }
                    }
                    original
                        .or_else(|| own.map(|own| (own, Gone::new())))
                        .and_then(|choices| {
                            Some(review::replay(
                                choices,
                                document.changes_since(generation).ok()?,
                            ))
                        })
                        .or_else(|| general.map(|general| (general, Gone::new())))
                });
                if let Some(base) = due {
                    match read {
                        Ok(loaded) => {
                            crate::app_log::job(
                                cx.entity_id(),
                                "scan-settings",
                                if loaded.is_some() { "merged" } else { "empty" },
                            );
                            document.scan.load_state = LoadState::Loaded;
                            if let Some((loaded, gone)) = loaded {
                                document.scan.apply_loaded(&base, loaded, &gone);
                            }
                            if document.scan.document_dirty {
                                document.scan.prefs_dirty += 1;
                                document.save_scan(cx);
                            }
                        }
                        Err(_) => {
                            crate::app_log::job(cx.entity_id(), "scan-settings", "failed");
                            document.scan.choices_due = Some(base);
                            document.scan.load_state = LoadState::Failed;
                        }
                    }
                } else {
                    document.finish_scan_load(read, cx);
                }
                document.ensure_scan_detection(pages, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_scan_load(
        &mut self,
        saved: std::io::Result<Option<(Options, Gone)>>,
        cx: &mut Context<Self>,
    ) {
        match saved {
            Ok(saved) => {
                crate::app_log::job(
                    cx.entity_id(),
                    "scan-settings",
                    if saved.is_some() { "loaded" } else { "empty" },
                );
                self.scan.load_state = LoadState::Loaded;
                if let Some((saved, gone)) = saved {
                    self.scan.apply_loaded(&Options::default(), saved, &gone);
                }
                session::log(
                    json!({"event": "scan-settings-read", "pages": self.scan.options.page_overrides.len()}),
                    cx,
                );
                if self.scan.has_pending_prefs() {
                    self.schedule_scan_save(cx);
                }
            }
            Err(error) => {
                crate::app_log::job(cx.entity_id(), "scan-settings", "failed");
                self.scan.load_state = LoadState::Failed;
                session::log(
                    json!({"event": "scan-settings-read-failed", "error": error.to_string()}),
                    cx,
                );
            }
        }
    }

    /// This document's own choices, if they changed, by the pages of its file: unsaved page changes
    /// may still be discarded.
    fn take_document_write(&mut self) -> Option<PendingDocumentWrite> {
        if !self.scan.document_dirty || self.scan.load_state != LoadState::Loaded {
            return None;
        }
        let on_disk = self.scan.on_disk.clone()?;
        let mut options = self.scan.options.clone();
        let mut preserved = Vec::new();
        // Without a working copy the pages are the file's, whatever was undone.
        if self.lease().is_some()
            && let Some(map) = self.moves_since(on_disk.generation).ok()?
        {
            let back = map.invert();
            Carry::new(&back).apply(&mut options);
            // The file still has the pages that are deleted or turned here, with what is stored for
            // them, whatever every page inherits now.
            preserved = back.not_as_before();
        }
        let pre_load = self.scan.choices_due.is_some();
        // The load under way brings the rest, which is then stored with them.
        self.scan.document_dirty = pre_load;
        let seq = on_disk.stored.submit();
        Some(PendingDocumentWrite {
            content: on_disk
                .file
                .version
                .as_deref()
                .and_then(|v| self.edits.as_ref()?.opening(v)),
            path: self.destination(),
            file: on_disk.file,
            sha256: on_disk.sha256,
            options,
            preserved,
            stored: on_disk.stored,
            seq,
            pre_load,
        })
    }

    /// Stores this document's own choices on a worker, where its file is hashed. The write outlives
    /// the document; a quit waits for it (`session::preserve`).
    fn store_document_choices(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = session::profile(cx) else {
            return;
        };
        let Some(own) = self.take_document_write() else {
            if self.scan.document_dirty && self.scan.on_disk.is_some() {
                self.scan.settle_prefs_flushes(false);
                if self.views.is_empty() {
                    let write_id = session::next_scan_write_id(cx);
                    notify_choices_not_stored(write_id, self.destination(), NotStored::Failed, cx);
                }
            }
            return;
        };
        let path = own.path.clone();
        let file = own.file.clone();
        let tracking = (own.stored.clone(), own.seq);
        let reading = self
            .scan
            .choices_due
            .as_ref()
            .zip(self.scan.on_disk.as_ref())
            .map(|(general, file)| (file.before_edits.clone(), general.clone()));
        let review = self.scan_review.clone();
        let write = move || {
            let outcome = preferences::write_document_with(
                &review,
                &profile,
                &own.path,
                &own.file,
                own.sha256.as_ref(),
                own.content.as_ref(),
                preferences::now_ms(),
                |previous| {
                    let (base, uncertain, options, rebased) =
                        own.stored
                            .prepare(&own.options, &own.preserved, own.pre_load, previous);
                    let frame = options.clone();
                    (
                        preferences::PreparedDocumentWrite {
                            options,
                            base,
                            uncertain,
                        },
                        (frame, rebased),
                    )
                },
                |(frame, rebased), outcome| match outcome {
                    preferences::DocumentWriteOutcome::Stored(saved) => {
                        own.stored
                            .mark_stored(own.seq, frame, own.pre_load, rebased);
                        if let Some((original, general)) = &reading {
                            original.get_or_init(|| {
                                (
                                    saved.previous.clone().unwrap_or_else(|| general.clone()),
                                    Gone::new(),
                                )
                            });
                        }
                    }
                    preferences::DocumentWriteOutcome::Uncertain { previous, .. } => {
                        own.stored.mark_uncertain(frame, own.pre_load, rebased);
                        if let Some((original, general)) = &reading {
                            original.get_or_init(|| {
                                (
                                    previous.clone().unwrap_or_else(|| general.clone()),
                                    Gone::new(),
                                )
                            });
                        }
                    }
                    preferences::DocumentWriteOutcome::Refused(_)
                    | preferences::DocumentWriteOutcome::Failed(_) => {}
                },
            );
            match outcome {
                preferences::DocumentWriteOutcome::Stored(saved) => {
                    Ok(Some(Ok((saved.file, saved.sha256))))
                }
                preferences::DocumentWriteOutcome::Refused(reason) => Ok(Some(Err(reason))),
                preferences::DocumentWriteOutcome::Uncertain { error, .. }
                | preferences::DocumentWriteOutcome::Failed(error) => Err(error),
            }
        };
        self.write_document_choices(path, file, Some(tracking), write, cx);
    }

    /// Runs `write`, which stores choices for `file` at `path`, on a worker; `None` when there were none.
    fn write_document_choices(
        &mut self,
        path: std::path::PathBuf,
        file: FileId,
        tracking: Option<(StoredChoices, u64)>,
        write: impl Fn() -> std::io::Result<Option<Result<(FileId, String), NotStored>>>
        + Send
        + Sync
        + 'static,
        cx: &mut Context<Self>,
    ) {
        let revision = file.revision;
        let generation = self.scan.on_disk.as_ref().map(|file| file.generation);
        let owner = tracking.as_ref().map(|(stored, _)| stored.id());
        let review = self.scan_review.clone();
        let notice_path = path.clone();
        let (done, ended) = oneshot::channel();
        // Each write holds only what changed since the one before, so they go in order.
        let earlier = session::scan_writes(Some(&path), cx);
        let serial = session::scan_write_started(path.clone(), owner, ended, cx);
        let write = std::sync::Arc::new(write);
        let tracked = tracking.clone();
        let work = cx.spawn(async move |_, cx| {
            if let Some(earlier) = earlier {
                earlier.await;
            }
            let mut attempt = 0;
            let written = loop {
                let write = write.clone();
                let task = files::run(path.clone(), cx.background_executor(), move || write());
                match task.await {
                    Err(_) if attempt < PREFS_RETRY_MAX => {
                        let delay = PREFS_RETRY_BASE_MS << attempt;
                        attempt += 1;
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(delay))
                            .await;
                    }
                    written => break written,
                }
            };
            let outcome = written.unwrap_or(Some(Err(NotStored::Failed)));
            let replaced = tracked.as_ref().is_some_and(|(stored, _)| {
                stored.is_replaced() && matches!(outcome, Some(Err(NotStored::FileChanged)))
            });
            let ok = replaced || outcome.as_ref().is_none_or(Result::is_ok);
            let _ = done.send(ok);
            (outcome, replaced)
        });
        cx.spawn(async move |this, cx| {
            let (written, replaced) = work.await;
            let _ = this.update(cx, |document, _| {
                if document.scan.on_disk.as_ref().is_some_and(|file| {
                    file.file.revision == revision && Some(file.generation) == generation
                }) && !matches!(written, Some(Err(_)))
                {
                    document.scan.carried_from = None;
                }
            });
            let Some(written) = written else {
                cx.update(|cx| session::scan_write_ended(serial, cx));
                return;
            };
            cx.update(|cx| {
                session::log(
                    json!({"event": "scan-choices-written", "ok": written.is_ok(),
                        "reason": written.as_ref().err().map(|reason| format!("{reason:?}"))}),
                    cx,
                );
            });
            let succeeded = written.is_ok();
            let reason = written.as_ref().err().copied();
            let latest = tracking
                .as_ref()
                .is_none_or(|(stored, seq)| stored.is_latest(*seq));
            let shown_in_tab = this
                .update(cx, |document, cx| {
                    let Some(on_disk) = &mut document.scan.on_disk else {
                        return true;
                    };
                    if on_disk.file.revision != revision || Some(on_disk.generation) != generation {
                        return true;
                    }
                    if latest {
                        // Only a failure for this file calls for another write.
                        document.scan.document_dirty |= written.is_err();
                        document.scan.not_stored = reason;
                    }
                    if tracking.is_none()
                        && document.scan_review == review
                        && let Ok((_, digest)) = &written
                        && on_disk.checkpoint_sha256.as_ref() == Some(digest)
                        && document.pending_scan.is_some()
                        && let Some((mapped, _)) = on_disk.before_edits.get()
                    {
                        document.pending_scan =
                            Some((digest.clone(), review::Review::encode_pages(mapped)));
                    }
                    document.know_file_hash(&revision, written.ok());
                    cx.notify();
                    !latest || document.views() > 0
                })
                .unwrap_or(false);
            cx.update(|cx| {
                if succeeded {
                    session::clear_scan_write_failure(&notice_path, serial, cx);
                } else if let Some(reason) = reason
                    && latest
                    && !replaced
                    && !shown_in_tab
                {
                    notify_choices_not_stored(serial, notice_path, reason, cx);
                }
                session::scan_write_ended(serial, cx);
            });
        })
        .detach();
    }

    /// Keeps what a read or write that had the content of the file at `revision` found it to be: while
    /// the file stays untouched, nothing has to read it whole again.
    fn know_file_hash(&mut self, revision: &str, found: Option<(FileId, String)>) {
        if let Some(on_disk) = &mut self.scan.on_disk
            && on_disk.file.revision == revision
            && let Some((file, sha256)) = found
        {
            on_disk.file = file;
            on_disk.sha256 = Some(sha256);
        }
    }

    /// A Save gave the file new bytes, those of `receipt`: the document's own choices belong to them
    /// now, and to no file that has taken the name since.
    pub(super) fn scan_file_saved(&mut self, receipt: Receipt, cx: &mut Context<Self>) {
        let replaced = self.scan.on_disk.take();
        if let Some(old) = &replaced {
            old.stored.mark_replaced();
        }
        let source = self.scan.carried_from.take().or(replaced);
        self.scan.on_disk = crate::engine::witness_revision(&receipt.witness).map(|revision| {
            let version = Some(receipt.witness);
            OnDisk {
                checkpoint_sha256: receipt.sha256.clone(),
                sha256: receipt.sha256,
                ..OnDisk::new(self.generation, FileId { revision, version })
            }
        });
        self.scan.not_stored = None;
        if self.scan.awaits_choices()
            && let Some(source) = source
        {
            // The edits made meanwhile go on top of what is taken along.
            if let Some(on_disk) = &mut self.scan.on_disk {
                on_disk.stored.set_base(self.scan.choices_due.clone());
            }
            self.carry_stored_choices(source, cx);
        }
        if self.scan.document_dirty
            || preferences::document_choices_differ(&self.scan.options, &Options::default())
        {
            self.scan.document_dirty = true;
            self.scan.prefs_dirty += 1;
            if self.scan.load_state == LoadState::Loaded {
                self.write_scan_preferences(cx);
            }
        }
    }

    /// A Save began. The stored choices are found by the hash of the file it replaces, so a worker reads
    /// that now: once the Save has ended, taking them along is one short write.
    pub(super) fn know_scan_source(&mut self, cx: &mut Context<Self>) {
        let (Some(profile), Some(edits), Some(on_disk)) =
            (session::profile(cx), &self.edits, &self.scan.on_disk)
        else {
            return;
        };
        let pending = self.pending_scan.is_some();
        if !self.scan.awaits_choices() || on_disk.known_hash(pending).is_some() {
            return;
        }
        let read = edits.sha256_beside_save(pending);
        let (revision, known) = (on_disk.file.revision.clone(), on_disk.before_save.clone());
        files::run_detached(self.destination(), cx.background_executor(), move || {
            let has_choices = preferences::load(&profile, preferences::now_ms())
                .is_ok_and(|saved| saved.has_documents());
            if (pending || has_choices)
                && known.get().is_none()
                && let Some(sha256) = read(&revision)
            {
                let _ = known.set(sha256);
            }
        });
    }

    /// The review has not read the choices stored for `source`, a file that Saves replaced since: a worker
    /// takes them along to the saved one, also when the document closes now.
    fn carry_stored_choices(&mut self, source: OnDisk, cx: &mut Context<Self>) {
        let (Some(profile), Some(destination)) = (session::profile(cx), self.scan.on_disk.as_ref())
        else {
            return;
        };
        let Ok(changes) = self.changes_since(source.generation) else {
            return;
        };
        let changes: Vec<_> = changes
            .map(|(map, carried)| (map.clone(), carried.clone()))
            .collect();
        let file = destination.file.clone();
        let original = destination.before_edits.clone();
        let checkpoint = self.pending_scan.clone();
        self.scan.carried_from = Some(source.clone());
        let opened = self
            .edits
            .as_ref()
            .map(|edits| edits.opened_sha256(checkpoint.is_some()));
        let to = preferences::DocumentWrite {
            review: self.scan_review.clone(),
            path: self.destination(),
            file: file.clone(),
            sha256: destination.sha256.clone(),
            content: None,
            options: Options::default(),
            base: None,
        };
        let path = to.path.clone();
        let write = move || {
            let now = preferences::now_ms();
            let saved = preferences::load(&profile, now)?;
            let prior = source.before_edits.get();
            // Only hash a large file when there is a document entry to find.
            let stored = if checkpoint.is_some() || saved.has_documents() {
                source
                    .known_hash(checkpoint.is_some())
                    .or(source.before_save.get())
                    .cloned()
                    .or_else(|| opened.as_ref()?(&source.file.revision))
                    .and_then(|sha256| {
                        let own = saved.review_options(&sha256, &to.review);
                        if let Some((digest, text)) = &checkpoint {
                            if *digest != sha256 {
                                return None;
                            }
                            return Self::decode_scan(
                                text,
                                own.unwrap_or_else(|| saved.preferences.clone()),
                            );
                        }
                        own
                    })
            } else {
                None
            };
            let Some(current) = stored.or_else(|| prior.map(|(options, _)| options.clone())) else {
                return Ok(None);
            };
            // Replay the persisted copy for the file, and keep the unedited
            // comparison separately if an earlier flush already wrote edits.
            let maps = || changes.iter().map(|(map, carried)| (map, carried));
            let gone = prior.map(|(_, gone)| gone.clone()).unwrap_or_default();
            let (options, missing) = review::replay((current, gone), maps());
            let pending = prior
                .map(|choices| review::replay(choices.clone(), maps()))
                .unwrap_or_else(|| (options.clone(), missing));
            let target = preferences::DocumentWrite {
                options,
                ..to.clone()
            };
            let written = preferences::write_document(&profile, &target, now)?;
            Ok(Some(written.map(|stored| {
                let _ = original.set(pending);
                (stored.file, stored.sha256)
            })))
        };
        self.write_document_choices(path, file, None, write, cx);
    }

    /// A flush cannot wait for the background read: an edit made before it
    /// finished is merged with the saved choices now, so it can be written.
    fn load_for_flush(&mut self, cx: &mut Context<Self>) {
        if self.scan.load_state == LoadState::Loaded
            || self.scan.prefs_dirty <= self.scan.prefs_saved
        {
            return;
        }
        let Some(profile) = session::profile(cx) else {
            return;
        };
        let retry = self.scan.load_state != LoadState::Loading;
        let saved = preferences::load(&profile, preferences::now_ms()).map(|saved| {
            // After a failed read, prove the file readable again so this flush can hand the
            // edit to the worker even on last detach. Keep the first flush's comparison base.
            if self.scan.choices_due.is_some() {
                return None;
            }
            let general = saved.preferences;
            if let Some(on_disk) = &mut self.scan.on_disk {
                on_disk.stored.set_base(Some(general.clone()));
            }
            self.scan.choices_due = Some(general.clone());
            Some((general, Gone::new()))
        });
        self.finish_scan_load(saved, cx);
        if retry && self.scan.load_state == LoadState::Loaded {
            self.read_choices(self.total_pages as u32, cx);
        }
    }

    /// Schedules a debounced preference write when choices were changed.
    /// Does not write until `open_scan` has loaded cleanly (PR-S03).
    fn save_scan(&mut self, cx: &mut Context<Self>) {
        if self.scan.has_pending_prefs() && self.scan.load_state == LoadState::Loaded {
            self.schedule_scan_save(cx);
        }
    }

    fn schedule_scan_save(&mut self, cx: &mut Context<Self>) {
        if session::profile(cx).is_none() {
            return;
        }
        self.scan.saves += 1;
        let save = self.scan.saves;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(PREFS_DEBOUNCE_MS))
                .await;
            let _ = this.update(cx, |document, cx| {
                if document.scan.saves == save {
                    document.write_scan_preferences(cx);
                }
            });
        })
        .detach();
    }

    /// Settles every waiting preference flush once any in-flight document-choice writes for this
    /// file have reported their real result, even if the document drops before they finish.
    fn settle_prefs_flushes_after_writes(&mut self, cx: &mut Context<Self>) {
        if self.scan.prefs_flushes.is_empty() {
            return;
        }
        if let Some(writes) = session::scan_writes_result(Some(&self.destination()), cx) {
            let waiters = std::mem::take(&mut self.scan.prefs_flushes);
            cx.background_executor()
                .spawn(async move {
                    let ok = writes.await;
                    for waiter in waiters {
                        let _ = waiter.send(ok);
                    }
                })
                .detach();
            return;
        }
        let unsaved_own = self.scan.on_disk.as_ref().is_some_and(|on_disk| {
            on_disk.stored.has_owed()
                || (self.scan.document_dirty
                    && (self.scan.choices_due.is_none()
                        || self.scan.load_state != LoadState::Loaded))
        });
        self.scan.settle_prefs_flushes(!unsaved_own);
    }

    fn write_scan_preferences(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = session::profile(cx) else {
            self.scan.settle_prefs_flushes(true);
            return;
        };
        self.store_document_choices(cx);
        if self.scan.prefs_writing {
            return;
        }
        if !self.scan.has_pending_prefs() {
            self.settle_prefs_flushes_after_writes(cx);
            return;
        }
        let target = self.scan.prefs_dirty;
        let patch = std::mem::take(&mut self.scan.pending_prefs_patch);
        if patch.is_empty() {
            self.scan.prefs_saved = self.scan.prefs_saved.max(target);
            self.settle_prefs_flushes_after_writes(cx);
            return;
        }
        self.scan.prefs_writing = true;
        cx.spawn(async move |this, cx| {
            let patch_for_write = patch.clone();
            let written = cx
                .background_executor()
                .spawn(async move {
                    preferences::update_patch(&profile, &patch_for_write, preferences::now_ms())
                })
                .await;
            let _ = this.update(cx, |document, cx| {
                document.scan.prefs_writing = false;
                session::log(
                    json!({"event": "scan-settings-written", "ok": written.is_ok()}),
                    cx,
                );
                match written {
                    Ok(()) => {
                        document.scan.prefs_saved = document.scan.prefs_saved.max(target);
                        document.scan.prefs_retries = 0;
                        if document.scan.has_pending_prefs() {
                            document.write_scan_preferences(cx);
                        } else {
                            document.settle_prefs_flushes_after_writes(cx);
                        }
                    }
                    Err(error) => {
                        if patch.reading_order.is_some()
                            && document.scan.prefs_retries == PREFS_RETRY_MAX
                        {
                            notify_order_failure(&error, cx);
                        }
                        // Keep `prefs_dirty > prefs_saved` and preserve unwritten fields under any
                        // newer edits so retries never lose a field.
                        let mut combined = patch;
                        combined.merge_from(&document.scan.pending_prefs_patch);
                        document.scan.pending_prefs_patch = combined;
                        document.scan.settle_prefs_flushes(false);
                        if document.scan.prefs_retries < PREFS_RETRY_MAX {
                            let attempt = document.scan.prefs_retries;
                            document.scan.prefs_retries += 1;
                            let delay = PREFS_RETRY_BASE_MS << attempt;
                            cx.spawn(async move |this, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(delay))
                                    .await;
                                let _ = this.update(cx, |document, cx| {
                                    if document.scan.has_pending_prefs() {
                                        document.write_scan_preferences(cx);
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Cancels any debounce timer and writes pending scan preferences immediately.
    pub fn flush_scan_preferences(&mut self, cx: &mut Context<Self>) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        self.load_for_flush(cx);
        self.scan.saves += 1;
        if self.scan.load_state != LoadState::Loaded
            && self.scan.prefs_dirty > self.scan.prefs_saved
            && session::profile(cx).is_some()
        {
            let _ = tx.send(false);
            return rx;
        }
        // Register the waiter before handing the document edit to its writer.
        self.scan.prefs_flushes.push(tx);
        self.write_scan_preferences(cx);
        rx
    }

    /// Synchronous flush when the document's last view detaches so closing within the 300 ms
    /// debounce never drops edits (PR-S03).
    pub fn flush_scan_preferences_sync(&mut self, cx: &mut Context<Self>) {
        self.load_for_flush(cx);
        self.store_document_choices(cx);
        self.scan.saves += 1;
        if !self.scan.has_pending_prefs() {
            self.settle_prefs_flushes_after_writes(cx);
            return;
        }
        let Some(profile) = session::profile(cx) else {
            self.scan.settle_prefs_flushes(true);
            return;
        };
        let target = self.scan.prefs_dirty;
        let patch = std::mem::take(&mut self.scan.pending_prefs_patch);
        let written = preferences::update_patch(&profile, &patch, preferences::now_ms());
        if let Err(error) = written {
            if patch.reading_order.is_some() {
                notify_order_failure(&error, cx);
            }
            let mut combined = patch;
            combined.merge_from(&self.scan.pending_prefs_patch);
            self.scan.pending_prefs_patch = combined;
            self.scan.settle_prefs_flushes(false);
        } else {
            self.scan.prefs_saved = self.scan.prefs_saved.max(target);
            self.scan.prefs_retries = 0;
            self.settle_prefs_flushes_after_writes(cx);
        }
    }

    pub fn scan_verifying(&self) -> bool {
        self.pending_scan.is_some()
    }

    pub fn scan_verification_failed(&self) -> bool {
        self.scan_verifying() && self.scan.load_state == LoadState::Failed
    }

    /// Whether turns, cuts, crop boxes and zones wait for the saved choices: a saved turn may still
    /// arrive, and coordinates would not fit it.
    pub fn scan_geometry_held(&self, cx: &gpui::App) -> bool {
        self.scan_verifying() || (self.scan.loading() && session::profile(cx).is_some())
    }

    /// One review edit, then detection for the new choices if they need it. Geometry does not change
    /// while it is held; the tools for it are disabled then.
    pub fn edit_scan(
        &mut self,
        pages: u32,
        edit: impl FnOnce(&mut crate::scan::settings::Options),
        cx: &mut Context<Self>,
    ) -> bool {
        if self.scan_verifying() || crate::application::update::sealed(cx) {
            return false;
        }
        let held = self.scan_geometry_held(cx);
        let edited = self.scan.edit(|options| {
            let mut next = options.clone();
            edit(&mut next);
            if !held || next.same_geometry(options) {
                *options = next;
            }
        });
        if edited {
            self.scan.reuse_folds(self.generation);
            crate::app_log::job(cx.entity_id(), "scan-settings", "edited");
            self.open_scan(pages, cx);
            self.save_scan(cx);
            cx.notify();
        }
        edited
    }

    pub fn step_scan(&mut self, pages: u32, redo: bool, cx: &mut Context<Self>) -> bool {
        if crate::application::update::sealed(cx) {
            return false;
        }
        let stepped = if redo {
            self.scan.redo()
        } else {
            self.scan.undo()
        };
        if stepped {
            self.scan.reuse_folds(self.generation);
            crate::app_log::job(
                cx.entity_id(),
                "scan-settings",
                if redo { "redo" } else { "undo" },
            );
            self.ensure_scan_detection(pages, cx);
            self.save_scan(cx);
            cx.notify();
        }
        stepped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        application::grant::Grant,
        scan::settings::{Binarization, LayoutMode, Margins},
        store::{lease::ReadLease, witness},
        workspace::recent::Recent,
    };
    use gpui::{App, AppContext};
    use std::{fs, sync::Arc};

    #[test]
    fn scan_failure_explains_when_blank_filtering_leaves_no_output() {
        let options = Options {
            skip_blank_pages: true,
            ..Default::default()
        };
        let no_output =
            crate::engine::Error::new("failed", "Scan cleanup produced no output pages");
        assert_eq!(
            failure(&no_output, &options),
            "scanCleanup.runDisabled.allBlank"
        );
        for reason in ["from XFA", "linked elsewhere"] {
            let error =
                crate::engine::Error::new("failed", format!("Cannot omit form answers {reason}"));
            assert_eq!(
                failure(&error, &options),
                "scanCleanup.errors.omittedAnswers"
            );
            assert_eq!(failure_detail(&error), None);
        }
        let other = crate::engine::Error::new("failed", "Other engine failure");
        assert_eq!(
            failure(&other, &options),
            "scanCleanup.errors.nativeFailure"
        );
        assert_eq!(
            failure(&no_output, &Options::default()),
            "scanCleanup.errors.nativeFailure"
        );
        assert_eq!(failure_detail(&other), None);
        let named = crate::engine::Error::new("failed", "Page 7: Missing scan plane path");
        assert_eq!(
            failure_detail(&named).as_deref(),
            Some("Page 7: Missing scan plane path")
        );
    }

    #[test]
    fn scan_failure_names_its_cause_in_every_language() {
        let options = Options::default();
        for code in [
            "encrypted",
            "needs-password",
            "too-large",
            "corrupt-xref",
            "damaged-image",
            "unsupported-filter",
            "no-pages",
            "invalid-request",
            "timeout",
        ] {
            let key = failure(&crate::engine::Error::new(code, "detail"), &options);
            assert_ne!(key, "scanCleanup.errors.nativeFailure", "{code}");
            for language in 0..crate::shell::catalog::LANGUAGES.len() {
                let strings = crate::shell::catalog::Strings::new(language);
                assert_ne!(strings.text(key), key, "{code}");
            }
        }
    }

    fn install_test_session(profile: std::path::PathBuf, cx: &mut App) {
        cx.set_global(crate::shell::settings::Settings::load(None));
        let recent = Recent::load(Some(&profile), false).unwrap();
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
        session::install(Some(profile), None, recent, options, (800., 600.), cx);
    }

    /// The document of a tab that opened `path`.
    fn opened(path: &std::path::Path, cx: &mut App) -> gpui::Entity<SharedDocument> {
        let revision = crate::engine::file_revision(path).unwrap();
        let grant = Grant::acquire(path.to_owned()).unwrap();
        cx.new(|cx| {
            let mut document = SharedDocument::new(path.to_owned(), revision, None, cx);
            document.adopt_grant(&grant);
            document
        })
    }

    fn restored(path: &std::path::Path, cx: &mut App) -> gpui::Entity<SharedDocument> {
        let document = opened(path, cx);
        document.update(cx, |doc, _| doc.scan_review = "continuing".into());
        document
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn general_choices_do_not_read_an_unsaved_book(cx: &mut gpui::TestAppContext) {
        use std::io::Read;
        use std::os::{fd::FromRawFd, unix::ffi::OsStrExt};
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("combined.pdf");
        fs::write(&pdf, b"%PDF-1.4").unwrap();
        let working = working_copy(dir.path(), &pdf);
        let mut saved = preferences::Saved::default();
        saved.preferences.skip_blank_pages = true;
        preferences::save(dir.path(), &saved).unwrap();

        // Observe actual file access, independent of mount-time atime policy.
        let path = std::ffi::CString::new(working.path.as_os_str().as_bytes()).unwrap();
        // SAFETY: take ownership only of a newly created, valid descriptor.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0);
        // SAFETY: fd is open and path is a live, terminated string.
        assert!(unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_ACCESS) } >= 0);
        // SAFETY: this is the descriptor's sole owner.
        let mut watch = unsafe { fs::File::from_raw_fd(fd) };
        let doc = cx.update(|cx| {
            install_test_session(dir.path().to_owned(), cx);
            let doc = opened(&pdf, cx);
            doc.update(cx, |doc, cx| {
                doc.working = Some(working.clone());
                doc.scan.on_disk = None;
                doc.open_scan(3, cx);
            });
            doc
        });
        cx.run_until_parked();
        cx.read(|cx| assert!(doc.read(cx).scan.options.skip_blank_pages));
        let mut events = [0; 256];
        assert_eq!(
            watch.read(&mut events).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        fs::read(&working.path).unwrap();
        assert!(watch.read(&mut events).unwrap() > 0);
    }

    #[gpui::test]
    fn checkpoint_choices_follow_the_reviewed_bytes(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, b"%PDF-1.4 original").unwrap();
        let working = working_copy(dir.path(), &pdf);
        let original = cx.update(|cx| {
            install_test_session(dir.path().to_owned(), cx);
            let doc = opened_and_read(&pdf, u64::MAX, cx);
            doc.update(cx, |doc, cx| {
                doc.start_scan_review(None, "");
                doc.open_scan(3, cx);
            });
            doc
        });
        cx.run_until_parked();
        let (saved, edited) = cx.update(|cx| {
            original.update(cx, |doc, _| {
                doc.scan.options.edit_page(2, |p| p.excluded = true);
                let saved = doc.scan_checkpoint().unwrap();
                doc.working = Some(working.clone());
                (saved, doc.scan_checkpoint().unwrap())
            })
        });
        fs::File::options()
            .write(true)
            .open(&pdf)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(100000))
            .unwrap();
        for (checkpoint, replace, lease, expected) in [
            (saved.clone(), false, None, true),
            (saved, true, None, false),
            (edited, false, Some(working), true),
        ] {
            if replace {
                fs::write(&pdf, b"%PDF-1.4 replaced").unwrap();
            }
            let doc = cx.update(|cx| {
                let doc = opened_and_read(&pdf, u64::MAX, cx);
                doc.update(cx, |doc, cx| {
                    doc.working = lease;
                    doc.start_scan_review(Some(checkpoint.clone()), "");
                    doc.open_scan(3, cx);
                    if doc.working.is_none() {
                        assert!(!doc.scan.options.page(2).excluded);
                        assert!(!doc.edit_scan(3, |o| o.edit_page(3, |p| p.excluded = true), cx));
                        assert_eq!(doc.scan_checkpoint(), Some(checkpoint));
                    }
                });
                doc
            });
            cx.run_until_parked();
            cx.update(|cx| assert_eq!(doc.read(cx).scan.options.page(2).excluded, expected));
        }
    }

    #[gpui::test]
    fn edit_during_load_merges_and_the_document_keeps_its_own_choices(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, b"%PDF-1.4 synthetic scan bytes").unwrap();

        let stored = Options {
            binarization: Binarization::Wolf,
            ..Default::default()
        };
        preferences::update(&profile, &stored, 1_000.0).unwrap();

        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            opened(&pdf, cx)
        });

        // Start loading, and immediately edit before the background load settles.
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                assert_eq!(doc.scan.load_state, LoadState::Loading);
                doc.edit_scan(3, |options| options.crop = false, cx);
                doc.edit_scan(
                    3,
                    |options| {
                        options.layout_mode = LayoutMode::ForceTwoPage;
                        options.edit_page(3, |p| p.excluded = true);
                    },
                    cx,
                );
            });
        });

        cx.run_until_parked();

        // In-memory document has both loaded general preferences and pre-load edits.
        cx.read(|cx| {
            let doc = document.read(cx);
            assert_eq!(doc.scan.load_state, LoadState::Loaded);
            assert_eq!(doc.scan.options.binarization, Binarization::Wolf);
            assert_eq!(doc.scan.options.layout_mode, LayoutMode::ForceTwoPage);
            assert!(!doc.scan.options.crop);
            assert!(doc.scan.options.page(3).excluded);
        });

        // The general preferences reach every document, the rest only this file when it opens again.
        cx.update(|cx| {
            document.update(cx, |doc, cx| doc.flush_scan_preferences_sync(cx));
        });
        let on_disk = preferences::load(&profile, 2_000.0).unwrap().preferences;
        assert_eq!(on_disk.binarization, Binarization::Wolf);
        assert!(!on_disk.crop);
        assert_eq!(on_disk.layout_mode, LayoutMode::Auto);
        assert!(on_disk.page_overrides.is_empty());

        cx.run_until_parked();
        let reopened = cx.update(|cx| opened(&pdf, cx));
        cx.update(|cx| reopened.update(cx, |doc, cx| doc.open_scan(3, cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = reopened.read(cx);
            assert_eq!(doc.scan.options.binarization, Binarization::Wolf);
            assert!(!doc.scan.options.crop);
            assert_eq!(doc.scan.options.layout_mode, LayoutMode::ForceTwoPage);
            assert!(!doc.scan.options.page(3).excluded);
        });
    }

    /// A checkpointed review with page 2 excluded.
    fn write_review_choices(profile: &std::path::Path, pdf: &std::path::Path) -> String {
        let hash = crate::preview_cache::hash_file(pdf).unwrap();
        let text = json!({
            "schemaVersion": 2,
            "settings": {"binarization": "wolf"},
            "documentOverrides": {
                hash: {
                    "lastUsedAtMs": preferences::now_ms(),
                    "layoutMode": "force-single",
                    "review": {"id": "continuing", "overrides": {"2": {"rotationDegrees": 0, "layoutOverride": "auto",
                        "excluded": true, "manualSplit": null}}},
                },
                "not a hash": {"future": true},
            },
        });
        fs::write(preferences::path(profile), text.to_string()).unwrap();
        text["documentOverrides"].to_string()
    }

    #[gpui::test]
    fn restoring_the_review_keeps_edits_beside_its_saved_choices(cx: &mut gpui::TestAppContext) {
        use crate::history::pages::PageMap;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        let other = dir.path().join("other.pdf");
        fs::write(&other, crate::whiteboard::build_blank_pdf(4)).unwrap();
        let stored = write_review_choices(&profile, &pdf);
        cx.update(|cx| install_test_session(profile.clone(), cx));
        let open = |path: &std::path::Path, cx: &mut gpui::TestAppContext| {
            cx.update(|cx| restored(path, cx))
        };

        // An edit made before the choices arrive is kept beside them.
        let document = open(&pdf, cx);
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                doc.edit_scan(
                    3,
                    |options| {
                        options.crop = false;
                        options.edit_page(3, |page| page.excluded = true);
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                assert_eq!(doc.scan.options.binarization, Binarization::Wolf);
                assert_eq!(doc.scan.options.layout_mode, LayoutMode::ForceSingle);
                assert!(doc.scan.options.page(2).excluded);
                assert!(doc.scan.options.page(3).excluded);
                assert!(!doc.scan.options.page(1).excluded);
                doc.flush_scan_preferences_sync(cx);
            });
        });
        // The file is hashed on a worker.
        cx.run_until_parked();
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(preferences::path(&profile)).unwrap()).unwrap();
        assert_eq!(written["settings"]["crop"], false);
        let old: serde_json::Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(
            written["documentOverrides"]["not a hash"],
            old["not a hash"]
        );
        let hash = crate::preview_cache::hash_file(&pdf).unwrap();
        let entry = &written["documentOverrides"][&hash];
        assert_eq!(entry["layoutMode"], "force-single");
        assert!(entry.get("review").is_none());
        assert_eq!(stored_exclusions(&profile, &pdf), [2, 3]);

        // A flush during the load does not lose them for a document that stays open.
        let flushed = open(&pdf, cx);
        cx.update(|cx| {
            flushed.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                doc.edit_scan(3, |options| options.auto_dewarp = true, cx);
                doc.flush_scan_preferences_sync(cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| assert!(flushed.read(cx).scan.options.page(2).excluded));

        // Pages moved during the load take their choices along.
        let moved = open(&pdf, cx);
        cx.update(|cx| {
            moved.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                doc.commit_moved(PageMap::move_pages(3, &[1], 3).unwrap(), cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let options = &moved.read(cx).scan.options;
            // Page 2 went last and page 3 took its place; both were left out.
            assert!(options.page(2).excluded);
            assert!(options.page(3).excluded);
            assert!(!options.page(1).excluded);
        });

        // Another file gets only the preferences.
        let foreign = open(&other, cx);
        cx.update(|cx| foreign.update(cx, |doc, cx| doc.open_scan(4, cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            let options = &foreign.read(cx).scan.options;
            assert_eq!(options.binarization, Binarization::Wolf);
            assert_eq!(options.layout_mode, LayoutMode::Auto);
            assert!(options.page_overrides.is_empty());
        });
    }

    /// Stores a cut and a box for pages 1 and 2 of `pdf`, which are both left out.
    fn write_placed_choices(profile: &std::path::Path, pdf: &std::path::Path) {
        write_review_choices(profile, pdf);
        let file = preferences::path(profile);
        let mut saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let hash = crate::preview_cache::hash_file(pdf).unwrap();
        let page = json!({"rotationDegrees": 0, "layoutOverride": "single", "excluded": true,
            "manualSplit": {"xNormalized": 0.4, "rotationDegrees": 0},
            "manualContentBoxes": {"full": {"rotationDegrees": 0, "xNormalized": 0.1,
                "yNormalized": 0.1, "widthNormalized": 0.5, "heightNormalized": 0.8}}});
        saved["documentOverrides"][&hash]["review"]["overrides"] = json!({"1": page, "2": page});
        fs::write(&file, saved.to_string()).unwrap();
    }

    /// Another pane deleted or turned page 2 before the stored choices were read.
    #[gpui::test]
    fn undo_brings_a_page_back_with_the_choices_that_arrived_while_it_was_gone(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::pages::PageMap;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_placed_choices(&profile, &pdf);
        cx.update(|cx| install_test_session(profile.clone(), cx));
        let working = working_copy(dir.path(), &pdf);
        let step = |document: &gpui::Entity<SharedDocument>,
                    map: PageMap,
                    cx: &mut gpui::TestAppContext| {
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.working = Some(working.clone());
                    doc.commit_step(map, Some(7), cx);
                });
            });
        };
        for change in [
            PageMap::delete(3, &[1]).unwrap(),
            PageMap::touch(3, &[1]).unwrap(),
        ] {
            for (before_the_load, undone_during_it) in
                [(false, false), (true, false), (false, true)]
            {
                let document = cx.update(|cx| restored(&pdf, cx));
                if before_the_load {
                    step(&document, change.clone(), cx);
                }
                // The load ends only when the test lets the workers run.
                cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
                if !before_the_load {
                    step(&document, change.clone(), cx);
                }
                if undone_during_it {
                    step(&document, change.invert(), cx);
                }
                cx.run_until_parked();
                if !undone_during_it {
                    cx.read(|cx| {
                        let page = document.read(cx).scan.options.page(2);
                        assert!(page.manual_split.is_none(), "{change:?}");
                    });
                    step(&document, change.invert(), cx);
                }
                cx.read(|cx| {
                    let scan = &document.read(cx).scan;
                    assert_eq!(scan.load_state, LoadState::Loaded);
                    let (kept, back) = (scan.options.page(1), scan.options.page(2));
                    assert!(back.manual_split.is_some(), "{change:?}");
                    assert!(back.manual_content_boxes.full.is_some());
                    assert_eq!(back, kept);
                    assert!(scan.options.page(3).is_default());
                });
            }
        }
    }

    /// Another pane turned or cropped page 2 while the stored choices were read.
    #[gpui::test]
    fn choices_stored_for_a_page_redrawn_during_the_load_come_without_boxes(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::pages::PageMap;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_placed_choices(&profile, &pdf);
        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            restored(&pdf, cx)
        });
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                doc.commit_moved(PageMap::touch(3, &[1]).unwrap(), cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let options = &document.read(cx).scan.options;
            let (same, redrawn) = (options.page(1), options.page(2));
            assert!(same.manual_split.is_some() && same.manual_content_boxes.full.is_some());
            assert!(redrawn.manual_split.is_none());
            assert!(redrawn.manual_content_boxes.is_empty());
            assert!(redrawn.excluded);
            assert_eq!(redrawn.layout_override, same.layout_override);
        });
    }

    #[gpui::test]
    fn a_cut_waits_for_the_saved_turn_of_its_page(cx: &mut gpui::TestAppContext) {
        use crate::scan::settings::Split;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);
        let file = preferences::path(&profile);
        let text = fs::read_to_string(&file).unwrap();
        let turned = text.replace("\"rotationDegrees\":0", "\"rotationDegrees\":90");
        assert_ne!(text, turned);
        fs::write(&file, turned).unwrap();
        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            restored(&pdf, cx)
        });
        let cut = |doc: &mut SharedDocument, turn, cx: &mut Context<SharedDocument>| {
            let split = Some(Split {
                x_normalized: 0.4,
                rotation_degrees: turn,
            });
            doc.edit_scan(3, |o| o.edit_page(2, |page| page.manual_split = split), cx);
        };
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                cut(doc, 0, cx);
                assert!(doc.scan.options.page(2).manual_split.is_none());
                assert!(!doc.scan.can_undo());
                // Choices without coordinates need not wait.
                doc.edit_scan(3, |o| o.edit_page(3, |page| page.excluded = true), cx);
                assert!(doc.scan.options.page(3).excluded);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                assert_eq!(doc.scan.options.page(2).rotation_degrees, 90);
                assert!(doc.scan.options.page(3).excluded);
                cut(doc, 90, cx);
                let page = doc.scan.options.page(2);
                assert_eq!(page.manual_split.unwrap().rotation_degrees, 90);
            });
        });
    }

    #[gpui::test]
    fn fresh_open_ignores_old_page_choices_in_preview_and_run(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_placed_choices(&profile, &pdf);
        let file = preferences::path(&profile);
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let hash = crate::preview_cache::hash_file(&pdf).unwrap();
        let entry = &mut legacy["documentOverrides"][hash];
        entry["overrides"] = entry["review"]["overrides"].take();
        entry.as_object_mut().unwrap().remove("review");
        fs::write(&file, legacy.to_string()).unwrap();
        cx.update(|cx| install_test_session(profile.clone(), cx));
        let page = crate::layout::PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        let run = |doc: &mut SharedDocument, cx: &mut Context<SharedDocument>| {
            let source = gpui::WeakEntity::new_invalid();
            doc.start_scan_run(None, [page; 3].into(), source, None, cx)
        };
        const HELD: Result<(), &str> = Err("scanCleanup.runDisabled.loadingChoices");

        // A flush in the middle of the load brings the general preferences, not yet the pages.
        for flushed in [false, true] {
            let document = cx.update(|cx| opened(&pdf, cx));
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.open_scan(3, cx);
                    if flushed {
                        doc.edit_scan(3, |options| options.auto_dewarp = true, cx);
                        doc.flush_scan_preferences_sync(cx);
                        assert_eq!(doc.scan.load_state, LoadState::Loaded);
                    }
                    assert_eq!(run(doc, cx), HELD);
                    assert!(!doc.scan.has_queued_run());
                });
            });
            cx.run_until_parked();
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.edits = Some(PilotEdit::new(pdf.clone(), None));
                    let (basis, _) = doc.scan_basis().unwrap();
                    doc.scan.begin(basis, 3);
                    assert_eq!(run(doc, cx), Ok(()));
                    let queued = doc.scan.queued_run.as_ref().unwrap();
                    assert!(
                        queued.options.page_overrides.is_empty(),
                        "flushed: {flushed}"
                    );
                    assert!(doc.scan.options.page_overrides.is_empty());
                    assert!(!queued.options.page(1).excluded);
                    doc.stop_scan_run(cx);
                });
            });
        }

        // Settings that cannot be read end the wait too.
        let file = preferences::path(&profile);
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        let document = cx.update(|cx| opened(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                assert_eq!(run(doc, cx), HELD);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                assert_eq!(doc.scan.load_state, LoadState::Failed);
                assert_ne!(run(doc, cx), HELD);
            });
        });
    }

    #[gpui::test]
    fn a_flush_during_the_load_writes_the_edit_before_it_reports_success(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, b"%PDF-1.4 synthetic early flush bytes").unwrap();
        let stored = Options {
            binarization: Binarization::Wolf,
            ..Default::default()
        };
        preferences::update(&profile, &stored, 1_000.0).unwrap();
        let on_disk = || preferences::load(&profile, 2_000.0).unwrap().preferences;

        for sync in [false, true] {
            preferences::update(&profile, &stored, 1_000.0).unwrap();
            let document = cx.update(|cx| {
                install_test_session(profile.clone(), cx);
                cx.new(|cx| SharedDocument::new(pdf.clone(), "rev".into(), None, cx))
            });
            let receipt = cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.open_scan(3, cx);
                    doc.edit_scan(3, |options| options.crop = false, cx);
                    assert_eq!(doc.scan.load_state, LoadState::Loading);
                    if sync {
                        doc.flush_scan_preferences_sync(cx);
                        None
                    } else {
                        Some(doc.flush_scan_preferences(cx))
                    }
                })
            });
            if let Some(mut receipt) = receipt {
                cx.run_until_parked();
                assert_eq!(receipt.try_recv().unwrap(), Some(true));
            }
            let saved = on_disk();
            assert!(!saved.crop, "sync {sync}");
            assert_eq!(saved.binarization, Binarization::Wolf, "sync {sync}");
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn a_last_detach_after_a_failed_read_writes_the_exclusion(cx: &mut gpui::TestAppContext) {
        flush_after_an_interrupted_read(false, cx);
    }

    #[gpui::test]
    fn a_flush_after_a_failed_read_needs_a_writer_to_report_success(cx: &mut gpui::TestAppContext) {
        flush_after_an_interrupted_read(true, cx);
    }

    fn flush_after_an_interrupted_read(asynchronous: bool, cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);
        let settings = preferences::path(&profile);
        let aside = profile.join("aside");
        let (release, held) = oneshot::channel();
        let (document, holding) = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            let holding = session::scan_write_started(pdf.clone(), None, held, cx);
            let document = restored(&pdf, cx);
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(3, cx);
                doc.edit_scan(3, |options| options.crop = false, cx);
                doc.flush_scan_preferences_sync(cx);
            });
            (document, holding)
        });
        cx.run_until_parked();
        assert!(
            !preferences::load(&profile, preferences::now_ms())
                .unwrap()
                .preferences
                .crop
        );
        // The general flush succeeded, but the document read and its retry both fail.
        fs::rename(&settings, &aside).unwrap();
        fs::create_dir(&settings).unwrap();
        release.send(true).unwrap();
        cx.update(|cx| session::scan_write_ended(holding, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                assert_eq!(doc.scan.load_state, LoadState::Failed);
                doc.open_scan(3, cx);
                doc.edit_scan(
                    3,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(document.read(cx).scan.load_state, LoadState::Failed));
        if asynchronous {
            let mut receipt =
                cx.update(|cx| document.update(cx, |doc, cx| doc.flush_scan_preferences(cx)));
            cx.run_until_parked();
            assert_eq!(receipt.try_recv().unwrap(), Some(false));
        }
        fs::remove_dir(&settings).unwrap();
        fs::rename(&aside, &settings).unwrap();
        // Hold any final read and write until the last owner has gone away.
        let (release, held) = oneshot::channel();
        let holding = cx.update(|cx| session::scan_write_started(pdf.clone(), None, held, cx));
        let receipt = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                if asynchronous {
                    Some(doc.flush_scan_preferences(cx))
                } else {
                    doc.detach(false, cx);
                    None
                }
            })
        });
        let weak = document.downgrade();
        drop(document);
        cx.run_until_parked();
        assert!(weak.upgrade().is_none());
        assert_eq!(stored_exclusions(&profile, &pdf), [2]);
        release.send(true).unwrap();
        cx.update(|cx| session::scan_write_ended(holding, cx));
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [2, 3]);
        if let Some(mut receipt) = receipt {
            assert_eq!(receipt.try_recv().unwrap(), Some(true));
        }
        let reopened = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| reopened.update(cx, |doc, cx| doc.open_scan(3, cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            let options = &reopened.read(cx).scan.options;
            assert!(options.page(2).excluded && options.page(3).excluded);
            assert!(!options.crop);
            assert_eq!(options.layout_mode, LayoutMode::ForceSingle);
        });
    }

    /// A working copy for a document whose unsaved page changes the test makes by hand.
    fn working_copy(dir: &std::path::Path, pdf: &std::path::Path) -> Arc<ReadLease> {
        let source = dir.join("changed.pdf");
        fs::write(&source, crate::whiteboard::build_blank_pdf(3)).unwrap();
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        let edits = PilotEdit::new(pdf.to_path_buf(), Some(store))
            .generated(dir.join("working.pdf"), &source)
            .unwrap();
        Arc::new(edits.projection().working.unwrap())
    }

    /// The pages left out of cleanup in what is stored for the bytes `pdf` has now.
    fn stored_exclusions(profile: &std::path::Path, pdf: &std::path::Path) -> Vec<u32> {
        let hash = crate::preview_cache::hash_file(pdf).unwrap();
        let now = preferences::now_ms();
        let options = preferences::load(profile, now)
            .unwrap()
            .document_options(&hash)
            .unwrap_or_default();
        (1..=3)
            .filter(|page| options.page(*page).excluded)
            .collect()
    }

    /// Moves only the time of the last change, as macOS does when it writes the date of the last use on a
    /// file just after it handed the file to the app. `rewritten` changes a byte as well.
    fn touch(pdf: &std::path::Path, rewritten: bool) {
        // Systems stamp a change with a clock that ticks every few milliseconds.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let fact = witness::path_fact(pdf).unwrap();
        let version = witness::approval(pdf).unwrap();
        if cfg!(target_os = "macos") && !rewritten {
            let marked = std::process::Command::new("/usr/bin/xattr")
                .args(["-w", "com.apple.lastuseddate#PS", "0123456789abcdef"])
                .arg(pdf)
                .status()
                .unwrap();
            assert!(marked.success());
        } else {
            let time = fs::metadata(pdf).unwrap().modified().unwrap();
            let mut bytes = fs::read(pdf).unwrap();
            *bytes.last_mut().unwrap() ^= 1;
            let mut file = fs::File::options().write(true).open(pdf).unwrap();
            if rewritten {
                std::io::Write::write_all(&mut file, &bytes).unwrap();
            }
            file.set_modified(time).unwrap();
        }
        assert_eq!(witness::path_fact(pdf).unwrap(), fact);
        assert_ne!(witness::approval(pdf).unwrap(), version);
    }

    /// The document of a tab that opened `pdf` and has read it, as `import` does.
    fn opened_and_read(
        pdf: &std::path::Path,
        limit: u64,
        cx: &mut App,
    ) -> gpui::Entity<SharedDocument> {
        let revision = crate::engine::file_revision(pdf).unwrap();
        let grant = Grant::acquire(pdf.to_owned()).unwrap();
        let edits = PilotEdit::new(pdf.to_owned(), None);
        edits.remember_content(limit);
        edits.remember_sample(limit);
        cx.new(|cx| {
            let mut document = SharedDocument::new(pdf.to_owned(), revision, Some(edits), cx);
            document.scan_review = "continuing".into();
            document.adopt_grant(&grant);
            document
        })
    }

    #[gpui::test]
    fn choices_are_stored_for_a_file_that_was_only_touched(cx: &mut gpui::TestAppContext) {
        for (early, rewritten) in [(true, false), (false, false), (true, true), (false, true)] {
            let case = format!("before the workspace: {early}, rewritten: {rewritten}");
            let dir = tempfile::tempdir().unwrap();
            let profile = dir.path().join("profile");
            fs::create_dir_all(&profile).unwrap();
            let pdf = dir.path().join("scan.pdf");
            fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
            let document = cx.update(|cx| {
                install_test_session(profile.clone(), cx);
                opened_and_read(&pdf, u64::MAX, cx)
            });
            if early {
                touch(&pdf, rewritten);
            }
            cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
            cx.run_until_parked();
            if !early {
                touch(&pdf, rewritten);
            }
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    let leave_out =
                        |options: &mut Options| options.edit_page(2, |page| page.excluded = true);
                    doc.edit_scan(3, leave_out, cx);
                    doc.flush_scan_preferences_sync(cx);
                });
            });
            cx.run_until_parked();
            let (stored, reason) = if rewritten {
                (vec![], Some(NotStored::FileChanged))
            } else {
                (vec![2], None)
            };
            assert_eq!(stored_exclusions(&profile, &pdf), stored, "{case}");
            cx.read(|cx| assert_eq!(document.read(cx).scan.not_stored, reason, "{case}"));
        }
    }

    /// A large file is not read whole when it opens.
    #[gpui::test]
    fn a_sample_keeps_the_choices_of_a_large_file_that_was_only_touched(
        cx: &mut gpui::TestAppContext,
    ) {
        const LIMIT: u64 = 6 << 20;
        for (case, kept) in [("touched", true), ("changed", false), ("dated", false)] {
            let dir = tempfile::tempdir().unwrap();
            let profile = dir.path().join("profile");
            fs::create_dir_all(&profile).unwrap();
            let pdf = dir.path().join("scan.pdf");
            fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
            let file = fs::File::options().write(true).open(&pdf).unwrap();
            file.set_len(2 * LIMIT).unwrap();
            drop(file);
            write_review_choices(&profile, &pdf);
            let document = cx.update(|cx| {
                install_test_session(profile.clone(), cx);
                opened_and_read(&pdf, LIMIT, cx)
            });
            match case {
                "touched" => touch(&pdf, false),
                // Its last byte, in the last block.
                "changed" => touch(&pdf, true),
                _ => {
                    let file = fs::File::options().write(true).open(&pdf).unwrap();
                    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
                    file.set_modified(later).unwrap();
                }
            }
            cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
            cx.run_until_parked();
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    assert_eq!(doc.scan.options.page(2).excluded, kept, "{case}");
                    let leave_out =
                        |options: &mut Options| options.edit_page(3, |page| page.excluded = true);
                    doc.edit_scan(3, leave_out, cx);
                    doc.flush_scan_preferences_sync(cx);
                });
            });
            cx.run_until_parked();
            let reason = (!kept).then_some(NotStored::FileChanged);
            cx.read(|cx| assert_eq!(document.read(cx).scan.not_stored, reason, "{case}"));
            if kept {
                assert_eq!(stored_exclusions(&profile, &pdf), [2, 3], "{case}");
            }
        }
    }

    #[gpui::test]
    fn stored_choices_load_for_a_file_that_was_only_touched(cx: &mut gpui::TestAppContext) {
        for rewritten in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let profile = dir.path().join("profile");
            fs::create_dir_all(&profile).unwrap();
            let pdf = dir.path().join("scan.pdf");
            fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
            write_review_choices(&profile, &pdf);
            let document = cx.update(|cx| {
                install_test_session(profile.clone(), cx);
                opened_and_read(&pdf, u64::MAX, cx)
            });
            touch(&pdf, rewritten);
            cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
            cx.run_until_parked();
            cx.read(|cx| {
                let options = &document.read(cx).scan.options;
                assert_eq!(options.page(2).excluded, !rewritten, "{rewritten}");
            });
        }
    }

    #[gpui::test]
    fn moved_choices_are_stored_for_the_pages_of_the_file(cx: &mut gpui::TestAppContext) {
        use crate::history::pages::PageMap;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();

        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            restored(&pdf, cx)
        });
        let working = working_copy(dir.path(), &pdf);
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                doc.edit_scan(
                    3,
                    |options| options.edit_page(1, |page| page.excluded = true),
                    cx,
                );
                doc.scan
                    .acknowledged_size_keys
                    .insert("1:full:SetsSize:Width:700.0:800.0:700.0:800.0".into());
                doc.working = Some(working);
                doc.commit_moved(PageMap::move_pages(3, &[0], 3).unwrap(), cx);
                assert!(doc.scan.acknowledged_size_keys.is_empty());
                assert!(doc.scan.options.page(3).excluded);
                assert!(!doc.scan.options.page(1).excluded);
                doc.flush_scan_preferences_sync(cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [1]);

        // The file still has the deleted page, with its choice.
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.commit_moved(PageMap::delete(3, &[2]).unwrap(), cx);
                doc.edit_scan(
                    2,
                    |options| options.edit_page(2, |page| page.excluded = true),
                    cx,
                );
                doc.flush_scan_preferences_sync(cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [1, 3]);

        // The saved file has two pages.
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(2)).unwrap();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.working = None;
                let receipt = Receipt {
                    witness: witness::path_fact(&pdf).unwrap().unwrap(),
                    sha256: crate::preview_cache::hash_file(&pdf).ok(),
                };
                doc.scan_file_saved(receipt, cx);
            });
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(PREFS_DEBOUNCE_MS));
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [2]);
        let on_disk = preferences::load(&profile, preferences::now_ms())
            .unwrap()
            .preferences;
        assert!(on_disk.page_overrides.is_empty());
    }

    #[gpui::test]
    fn choices_of_the_file_reach_a_document_whose_pages_moved_before(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::pages::PageMap;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);
        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            restored(&pdf, cx)
        });
        let working = working_copy(dir.path(), &pdf);
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.working = Some(working);
                doc.commit_moved(PageMap::move_pages(3, &[1], 3).unwrap(), cx);
                doc.open_scan(3, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                assert!(doc.scan.options.page(3).excluded);
                assert!(!doc.scan.options.page(2).excluded);
                doc.edit_scan(
                    3,
                    |options| {
                        options.edit_page(3, |page| page.excluded = false);
                        options.edit_page(1, |page| page.excluded = true);
                    },
                    cx,
                );
                doc.detach(true, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [1]);
    }

    #[gpui::test]
    fn a_tab_closed_during_restore_keeps_its_edits_over_saved_choices(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);
        // The margins of this document differ from the general ones.
        let file = preferences::path(&profile);
        let mut stored: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let hash = crate::preview_cache::hash_file(&pdf).unwrap();
        stored["settings"]["marginsMm"] = json!(Margins::all(8.0));
        stored["documentOverrides"][hash.as_str()]["marginsMm"] = json!(Margins::all(5.0));
        fs::write(&file, stored.to_string()).unwrap();
        cx.update(|cx| install_test_session(profile.clone(), cx));
        let open_and_edit = |page, close, cx: &mut gpui::TestAppContext| {
            let document = cx.update(|cx| restored(&pdf, cx));
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.open_scan(3, cx);
                    doc.edit_scan(
                        3,
                        |options| options.edit_page(page, |page| page.excluded = true),
                        cx,
                    );
                    if close {
                        doc.detach(false, cx);
                    } else {
                        doc.flush_scan_preferences_sync(cx);
                    }
                });
            });
            document
        };

        drop(open_and_edit(3, true, cx));
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [2, 3]);

        // The same write while the tab stays open.
        let document = open_and_edit(1, false, cx);
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [1, 2, 3]);
        cx.read(|cx| {
            let options = &document.read(cx).scan.options;
            assert!((1..=3).all(|page| options.page(page).excluded));
            assert_eq!(options.margins_mm, Margins::all(5.0));
            assert_eq!(options.layout_mode, LayoutMode::ForceSingle);
        });
    }

    #[gpui::test]
    fn copies_of_one_file_keep_each_others_changes(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let files = ["one.pdf", "two.pdf"].map(|name| {
            let file = dir.path().join(name);
            fs::write(&file, crate::whiteboard::build_blank_pdf(3)).unwrap();
            file
        });
        write_review_choices(&profile, &files[0]);
        cx.update(|cx| install_test_session(profile.clone(), cx));
        let copies = files.clone().map(|file| {
            cx.update(|cx| {
                let document = restored(&file, cx);
                document.update(cx, |doc, cx| doc.open_scan(3, cx));
                document
            })
        });
        cx.run_until_parked();
        let set = |copy: usize, page: u32, excluded: bool, cx: &mut App| {
            copies[copy].update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| options.edit_page(page, |page| page.excluded = excluded),
                    cx,
                );
                doc.flush_scan_preferences_sync(cx);
            });
        };
        cx.update(|cx| {
            set(0, 1, true, cx);
            set(1, 3, true, cx);
        });
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &files[0]), [1, 2, 3]);

        // Writes that follow each other at once end with the last choice.
        cx.update(|cx| {
            set(0, 2, false, cx);
            set(0, 1, false, cx);
            set(0, 1, true, cx);
            set(0, 1, false, cx);
        });
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &files[0]), [3]);
    }

    #[gpui::test]
    fn a_file_replaced_before_the_first_write_gets_no_choices(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, b"%PDF-1.4 first").unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let time = fs::metadata(&pdf).unwrap().modified().unwrap();
        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            restored(&pdf, cx)
        });
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
            });
        });
        cx.run_until_parked();

        // Another file of the same size and time takes the name.
        fs::remove_file(&pdf).unwrap();
        fs::write(&pdf, b"%PDF-1.4 other").unwrap();
        let file = fs::File::options().write(true).open(&pdf).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        assert_eq!(crate::engine::file_revision(&pdf).unwrap(), revision);
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| options.edit_page(1, |page| page.excluded = true),
                    cx,
                );
                doc.flush_scan_preferences_sync(cx);
            });
        });
        cx.run_until_parked();
        assert!(stored_exclusions(&profile, &pdf).is_empty());
        cx.read(|cx| {
            let reason = document.read(cx).scan.not_stored;
            assert_eq!(reason, Some(NotStored::FileChanged));
        });
    }

    /// The choices of a page of `pdf` stored for the bytes it has now.
    fn stored_page(
        profile: &std::path::Path,
        pdf: &std::path::Path,
        page: u32,
    ) -> crate::scan::settings::PageOverride {
        let hash = crate::preview_cache::hash_file(pdf).unwrap();
        let now = preferences::now_ms();
        let saved = preferences::load(profile, now).unwrap();
        saved.document_options(&hash).unwrap().page(page)
    }

    /// A page turned here but not in the file keeps there what it had, also when that is no crop and
    /// every page has one by now.
    #[gpui::test]
    fn a_page_turned_but_not_saved_keeps_its_own_choices_in_the_file(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            history::pages::PageMap,
            scan::settings::{CopyScope, Rect},
        };

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            restored(&pdf, cx)
        });
        let working = working_copy(dir.path(), &pdf);
        cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
        cx.run_until_parked();
        // The entry of the file says nothing of page 2: it has no crop.
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                doc.flush_scan_preferences_sync(cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [3]);
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.working = Some(working);
                doc.commit_moved(PageMap::touch(3, &[1]).unwrap(), cx);
            });
        });
        // The new crop is drawn on the page as it is turned here.
        let turned = Rect {
            rotation_degrees: 0,
            x_normalized: 0.1,
            y_normalized: 0.1,
            width_normalized: 0.6,
            height_normalized: 0.8,
        };
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| {
                        options.edit_page(2, |page| page.manual_content_boxes.full = Some(turned));
                        options.copy_page_to_scope(2, 3, &[2], CopyScope::All);
                    },
                    cx,
                );
                doc.flush_scan_preferences_sync(cx);
            });
        });
        cx.run_until_parked();
        let stored = |page| stored_page(&profile, &pdf, page).manual_content_boxes.full;
        assert_eq!(stored(1), Some(turned));
        assert_eq!(stored(2), None, "the file's page is not turned");
        cx.read(|cx| {
            let page = document.read(cx).scan.options.page(2);
            assert_eq!(page.manual_content_boxes.full, Some(turned));
        });
    }

    /// Another program can write the file between the end of a Save and its news reaching the window.
    #[gpui::test]
    fn a_file_replaced_right_after_a_save_gets_no_choices(cx: &mut gpui::TestAppContext) {
        use crate::{pilot_edit::NoteDraft, workspace::document::FailedSave};

        let page = crate::layout::PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        for replaced in [None, Some("another size"), Some("the same size and time")] {
            let dir = tempfile::tempdir().unwrap();
            let profile = dir.path().join("profile");
            fs::create_dir_all(&profile).unwrap();
            let pdf = dir.path().join("scan.pdf");
            fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
            let revision = crate::engine::file_revision(&pdf).unwrap();
            let document = cx.update(|cx| {
                install_test_session(profile.clone(), cx);
                let grant = Grant::acquire(pdf.clone()).unwrap();
                let mut edits = PilotEdit::new(pdf.clone(), None);
                edits.import(vec![], &revision).unwrap();
                edits.set_fake_publish_for_test();
                let mut note = NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
                note.text = "A note to save".into();
                edits.accept_sticky(note).unwrap();
                cx.new(|cx| {
                    let mut document =
                        SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx);
                    document.scan_review = "continuing".into();
                    document.adopt_grant(&grant);
                    document
                })
            });
            cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
            cx.run_until_parked();
            let ticket = cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.edit_scan(
                        3,
                        |options| options.edit_page(1, |page| page.excluded = true),
                        cx,
                    );
                    doc.begin_save(FailedSave::Save, &revision, Arc::from([page]), cx)
                        .unwrap()
                        .unwrap()
                })
            });
            let done = ticket.run();
            match replaced {
                None => {}
                Some("another size") => {
                    fs::write(&pdf, crate::whiteboard::build_blank_pdf(2)).unwrap();
                }
                // Neither the size, the time nor the file id tells the store.
                Some(_) => {
                    let fact = witness::path_fact(&pdf).unwrap();
                    let time = fs::metadata(&pdf).unwrap().modified().unwrap();
                    let mut bytes = fs::read(&pdf).unwrap();
                    *bytes.last_mut().unwrap() ^= 1;
                    let mut file = fs::File::options().write(true).open(&pdf).unwrap();
                    std::io::Write::write_all(&mut file, &bytes).unwrap();
                    file.set_modified(time).unwrap();
                    drop(file);
                    assert_eq!(witness::path_fact(&pdf).unwrap(), fact);
                }
            }
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.finish_save(done, cx).unwrap();
                    // A view that opens the file again does not make it the one that was saved.
                    doc.adopt_grant(&Grant::acquire(pdf.clone()).unwrap());
                    doc.flush_scan_preferences_sync(cx);
                });
            });
            cx.run_until_parked();
            let (stored, reason) = if replaced.is_some() {
                (vec![], Some(NotStored::FileChanged))
            } else {
                (vec![1], None)
            };
            assert_eq!(stored_exclusions(&profile, &pdf), stored);
            cx.read(|cx| assert_eq!(document.read(cx).scan.not_stored, reason));
        }
    }

    #[gpui::test]
    fn choices_for_too_many_pages_are_reported_until_there_are_fewer(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            restored(&pdf, cx)
        });
        cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
        cx.run_until_parked();
        let limit = preferences::DOCUMENT_MAX_PAGES as u32;
        for (first, excluded, reason, stored) in [
            (1, true, Some(NotStored::TooManyPages), vec![]),
            (4, false, None, vec![1, 2, 3]),
        ] {
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.edit_scan(
                        3,
                        |options| {
                            for page in first..=limit + 1 {
                                options.edit_page(page, |page| page.excluded = excluded);
                            }
                        },
                        cx,
                    );
                    doc.flush_scan_preferences_sync(cx);
                });
            });
            cx.run_until_parked();
            assert_eq!(cx.read(|cx| document.read(cx).scan.not_stored), reason);
            assert_eq!(stored_exclusions(&profile, &pdf), stored);
        }
    }

    /// The tab closes and opens again before the file is hashed, and a preference goes back to its
    /// default meanwhile.
    #[gpui::test]
    fn a_preference_reset_while_the_choices_load_stays_reset(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);
        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            restored(&pdf, cx)
        });
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                doc.edit_scan(3, |o| o.edit_page(3, |page| page.excluded = true), cx);
                doc.flush_scan_preferences_sync(cx);
                assert!(doc.scan.loading(), "the file is not hashed yet");
                assert_eq!(doc.scan.options.binarization, Binarization::Wolf);
                let default = Options::default().binarization;
                doc.edit_scan(3, |options| options.binarization = default, cx);
                doc.flush_scan_preferences_sync(cx);
            });
        });
        cx.run_until_parked();
        let default = Options::default().binarization;
        cx.read(|cx| {
            let options = &document.read(cx).scan.options;
            assert_eq!(options.binarization, default);
            assert!(options.page(2).excluded && options.page(3).excluded);
        });
        let stored = preferences::load(&profile, preferences::now_ms()).unwrap();
        assert_eq!(stored.preferences.binarization, default);
    }

    #[test]
    fn an_edit_past_the_engines_zone_limit_changes_nothing() {
        use crate::scan::settings::ZonePolygon;

        let mut review = crate::scan::review::Review::default();
        let mut fill = |count| {
            let zone = ZonePolygon {
                points: Vec::new(),
                rotation_degrees: 0,
            };
            review.edit(|options| {
                options.edit_page(1, |page| page.manual_zones.fill = vec![zone; count])
            })
        };
        assert!(fill(256));
        assert!(!fill(257));
        assert_eq!(review.options.page(1).manual_zones.fill.len(), 256);
    }

    #[gpui::test]
    fn a_quit_waits_for_the_write_but_a_new_open_starts_fresh(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        let hash = crate::preview_cache::hash_file(&pdf).unwrap();
        cx.update(|cx| install_test_session(profile.clone(), cx));
        let open = |cx: &mut gpui::TestAppContext| {
            let document = cx.update(|cx| opened(&pdf, cx));
            cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
            document
        };
        let exclude_and_close = |document: gpui::Entity<SharedDocument>, page, cx: &mut App| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| options.edit_page(page, |page| page.excluded = true),
                    cx,
                );
                doc.detach(false, cx);
            });
        };
        let excluded = |page| {
            preferences::load(&profile, preferences::now_ms())
                .unwrap()
                .document_options(&hash)
                .is_some_and(|options| options.page(page).excluded)
        };
        let quit = |cx: &mut App| {
            let ended = std::rc::Rc::new(std::cell::Cell::new(None));
            let preserved = session::preserve(cx);
            let done = ended.clone();
            cx.spawn(async move |_| {
                done.set(Some(preserved.await));
            })
            .detach();
            ended
        };

        // The quit has waited for the write of the closed tab.
        let document = open(cx);
        cx.run_until_parked();
        let ended = cx.update(|cx| {
            exclude_and_close(document, 1, cx);
            quit(cx)
        });
        while ended.get().is_none() {
            assert!(cx.executor().tick(), "the quit never ended");
        }
        assert_eq!(ended.get(), Some(true));
        assert!(excluded(1));

        // An immediate reopen ignores even a late write.
        let document = open(cx);
        cx.run_until_parked();
        cx.update(|cx| exclude_and_close(document, 2, cx));
        let document = open(cx);
        cx.run_until_parked();
        cx.read(|cx| {
            let options = &document.read(cx).scan.options;
            assert!(options.page_overrides.is_empty());
        });

        // Reset leaves nothing behind for the next open.
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(3, |options| *options = Options::default(), cx);
                doc.detach(false, cx);
            });
        });
        cx.run_until_parked();
        let document = open(cx);
        cx.run_until_parked();
        cx.read(|cx| assert!(document.read(cx).scan.options.page_overrides.is_empty()));

        // A write that cannot end holds the quit only for its bound and counts as not preserved.
        let file = preferences::path(&profile);
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        let ended = cx.update(|cx| {
            exclude_and_close(document, 3, cx);
            quit(cx)
        });
        cx.run_until_parked();
        assert_eq!(ended.get(), None);
        cx.executor().advance_clock(session::SCAN_WRITES_WAIT);
        cx.run_until_parked();
        assert_eq!(ended.get(), Some(false));
    }

    #[gpui::test]
    fn failed_write_stays_dirty_and_retries_when_writable(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, b"%PDF-1.4 synthetic retry bytes").unwrap();

        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            cx.new(|cx| SharedDocument::new(pdf.clone(), "rev".into(), None, cx))
        });

        cx.update(|cx| {
            document.update(cx, |doc, cx| doc.open_scan(2, cx));
        });
        cx.run_until_parked();

        // Block writes by placing a directory at the preferences path.
        let file = preferences::path(&profile);
        fs::create_dir(&file).unwrap();

        let mut first = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    2,
                    |options| options.binarization = Binarization::Sauvola,
                    cx,
                );
                doc.flush_scan_preferences(cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(first.try_recv().unwrap(), Some(false));
        cx.read(|cx| {
            assert!(
                document.read(cx).scan.has_pending_prefs(),
                "a failed write must stay pending for retry"
            );
        });

        // Clear the obstacle and verify the retry writes the pending edit.
        fs::remove_dir(&file).unwrap();
        let mut second =
            cx.update(|cx| document.update(cx, |doc, cx| doc.flush_scan_preferences(cx)));
        cx.run_until_parked();
        assert_eq!(second.try_recv().unwrap(), Some(true));
        cx.read(|cx| {
            assert!(!document.read(cx).scan.has_pending_prefs());
        });
        let on_disk = preferences::load(&profile, 3_000.0).unwrap().preferences;
        assert_eq!(on_disk.binarization, Binarization::Sauvola);
    }

    #[gpui::test]
    fn load_error_refuses_to_overwrite_existing_file(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let file = preferences::path(&profile);
        fs::create_dir(&file).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, b"%PDF-1.4 synthetic load-err bytes").unwrap();

        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            cx.new(|cx| SharedDocument::new(pdf.clone(), "rev".into(), None, cx))
        });

        cx.update(|cx| {
            document.update(cx, |doc, cx| doc.open_scan(2, cx));
        });
        cx.run_until_parked();

        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                assert_eq!(doc.scan.load_state, LoadState::Failed);
                doc.edit_scan(2, |options| options.crop = false, cx);
                doc.flush_scan_preferences_sync(cx);
            });
        });
        assert!(file.is_dir(), "failed load must not overwrite preferences");
    }

    #[gpui::test]
    fn scan_refuses_a_replaced_source(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let document = cx.update(|cx| {
            install_test_session(dir.path().into(), cx);
            cx.new(|cx| {
                let edits = PilotEdit::new(pdf.clone(), None);
                SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx)
            })
        });
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(2)).unwrap();
        document.update(cx, |doc, cx| {
            assert_eq!(
                doc.start_scan_run(
                    None,
                    [].into(),
                    gpui::WeakEntity::new_invalid(),
                    Some(&revision),
                    cx
                ),
                Err("scanCleanup.documentChangedBeforeRun")
            );
        });
    }

    #[gpui::test]
    fn the_first_note_keeps_the_detected_pages(cx: &mut gpui::TestAppContext) {
        use crate::{pilot_edit::NoteDraft, scan::job::Records};

        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let store = crate::store::Store::open(&dir.path().join("store")).unwrap();
        let document = cx.update(|cx| {
            install_test_session(dir.path().into(), cx);
            let edits = PilotEdit::new(pdf.clone(), Some(store));
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
        });
        document.update(cx, |doc, _| {
            let options = doc.scan.options.clone();
            let detection = options.detection_signature();
            let records = |basis| Records::for_test(dir.path(), basis, detection.clone(), vec![]);
            let (opened, _) = doc.scan_basis().unwrap();
            let detected = records(opened.clone());

            let page = crate::layout::PageBox {
                view_box: [0., 0., 595., 842.],
                rotation: 0,
                user_unit: 1.,
            };
            let mut note = NoteDraft::sticky(0, page, [100., 100.], "#ffc400").unwrap();
            note.text = "Note".into();
            let edits = doc.edits.as_mut().unwrap();
            edits.accept_sticky(note).unwrap();
            let permit = std::sync::Arc::new(());
            let writer = std::sync::Arc::downgrade(&permit);
            let stored = edits.clone();
            stored
                .store_drafts(&revision, &Default::default(), &writer)
                .unwrap();
            // Not what this machine's disk has: a nearly full one makes no copy.
            crate::store::ROOM.set(Some(true));
            edits.clone().keep_copy(&mut Default::default());
            crate::store::ROOM.set(None);

            let (copy, _) = doc.scan_basis().unwrap();
            assert_ne!(copy.input, opened.input, "the note made a private copy");
            assert!(detected.fits(&copy, &options));
            // The run that was asked for before the note fits what is detected after it.
            assert!(records(copy.clone()).fits(&opened, &options));

            // Pages of a file that was replaced after it was opened are not those of the copy.
            let mut replaced = opened;
            replaced.file_revision = Some("another".into());
            assert!(!records(replaced).fits(&copy, &options));
            let mut later = copy;
            later.generation += 1;
            assert!(!detected.fits(&later, &options));
        });
    }

    #[gpui::test]
    fn a_recovered_note_does_not_block_scan_cleanup(cx: &mut gpui::TestAppContext) {
        use crate::{layout::PageBox, pilot_edit::NoteDraft};

        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("recover.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let page = PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        let document = cx.update(|cx| {
            install_test_session(dir.path().into(), cx);
            let mut edits = PilotEdit::new(pdf.clone(), None);
            let mut note = NoteDraft::sticky(0, page, [100., 100.], "#ffc400").unwrap();
            note.text = "Recovered note".into();
            edits.accept_sticky(note).unwrap();
            crate::workspace::document::recovered(pdf, edits, Default::default(), cx)
        });

        document.update(cx, |doc, cx| {
            let (basis, _) = doc.scan_basis().unwrap();
            doc.scan.begin(basis, 1);
            doc.start_scan_run(
                None,
                [page].into(),
                gpui::WeakEntity::new_invalid(),
                Some(&revision),
                cx,
            )
            .unwrap();
            assert!(doc.scan.has_queued_run());
        });
    }

    /// Scan Cleanup need not be opened for a Save to take the stored choices along to the new file.
    #[gpui::test]
    fn a_save_takes_the_stored_choices_along(cx: &mut gpui::TestAppContext) {
        use crate::{history::pages::PageMap, workspace::document::FailedSave};

        for case in [
            "new divider",
            "never opened",
            "closed at once",
            "pages moved",
            "loading",
            "damaged",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let profile = dir.path().join("profile");
            let pdf = dir.path().join("scan.pdf");
            let (document, revision, page) = annotated(&profile, &pdf, cx);
            if case == "new divider" {
                cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
                cx.run_until_parked();
                cx.update(|cx| {
                    document.update(cx, |doc, cx| {
                        doc.edit_scan(
                            3,
                            |o| {
                                o.edit_page(1, |p| {
                                    p.manual_split = Some(crate::scan::settings::Split {
                                        x_normalized: 0.53,
                                        rotation_degrees: 0,
                                    });
                                })
                            },
                            cx,
                        );
                    })
                });
            }
            if case == "damaged" {
                fs::write(preferences::path(&profile), b"{ damaged").unwrap();
            }
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    if case == "pages moved" {
                        doc.commit_moved(PageMap::move_pages(3, &[1], 3).unwrap(), cx);
                    }
                    if case == "loading" {
                        doc.open_scan(3, cx);
                    }
                    let ticket = doc
                        .begin_save(FailedSave::Save, &revision, Arc::from([page]), cx)
                        .unwrap()
                        .unwrap();
                    // The Save puts a new file in the place of the opened one.
                    let mut saved = fs::read(&pdf).unwrap();
                    saved.extend(b"% a note");
                    fs::write(dir.path().join("new.pdf"), saved).unwrap();
                    fs::rename(dir.path().join("new.pdf"), &pdf).unwrap();
                    doc.finish_save(ticket.run(), cx).unwrap();
                });
            });
            let left_out = if case == "pages moved" { 3 } else { 2 };
            if case == "damaged" {
                cx.run_until_parked();
                assert!(
                    !preferences::path(&profile).exists(),
                    "Save read the bad file"
                );
                cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
                cx.run_until_parked();
                assert!(preferences::take_reset(&profile));
                assert!(!preferences::take_reset(&profile));
                continue;
            }
            if case == "closed at once" {
                drop(document);
                cx.run_until_parked();
            } else {
                // A view that opens right after the Save already finds them.
                cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
                cx.run_until_parked();
                cx.read(|cx| {
                    let scan = &document.read(cx).scan;
                    assert_eq!(scan.load_state, LoadState::Loaded, "{case}");
                    assert!(scan.options.page(left_out).excluded, "{case}");
                    if case == "new divider" {
                        let (digest, text) = document.read(cx).scan_checkpoint().unwrap();
                        assert_eq!(digest, crate::preview_cache::hash_file(&pdf).unwrap());
                        let restored =
                            SharedDocument::decode_scan(&text, Options::default()).unwrap();
                        assert!(restored.page(2).excluded);
                        assert_eq!(restored.page(1).manual_split.unwrap().x_normalized, 0.53);
                        assert_eq!(
                            scan.options.page(1).manual_split.unwrap().x_normalized,
                            0.53
                        );
                    }
                    assert_eq!(scan.options.layout_mode, LayoutMode::ForceSingle, "{case}");
                });
            }
            assert_eq!(stored_exclusions(&profile, &pdf), [left_out], "{case}");
        }
    }

    /// A document with the restored choices whose Save is faked, and its first page.
    fn annotated(
        profile: &std::path::Path,
        pdf: &std::path::Path,
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::Entity<SharedDocument>, String, crate::layout::PageBox) {
        let page = crate::layout::PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        fs::create_dir_all(profile).unwrap();
        fs::write(pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(profile, pdf);
        let revision = crate::engine::file_revision(pdf).unwrap();
        let document = cx.update(|cx| {
            install_test_session(profile.to_owned(), cx);
            let grant = Grant::acquire(pdf.to_owned()).unwrap();
            let mut edits = PilotEdit::new(pdf.to_owned(), None);
            edits.import(vec![], &revision).unwrap();
            edits.set_fake_publish_for_test();
            let mut note =
                crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
            note.text = "A note to save".into();
            edits.accept_sticky(note).unwrap();
            cx.new(|cx| {
                let mut document =
                    SharedDocument::new(pdf.to_owned(), revision.clone(), Some(edits), cx);
                document.scan_review = "continuing".into();
                document.adopt_grant(&grant);
                document
            })
        });
        (document, revision, page)
    }

    fn excluded_checkpoint(path: &std::path::Path) -> ScanCheckpoint {
        let mut review = review::Review::default();
        review.options.edit_page(3, |p| p.excluded = true);
        (
            crate::preview_cache::hash_file(path).unwrap(),
            review.checkpoint().unwrap(),
        )
    }

    fn annotated_and_read(
        profile: &std::path::Path,
        pdf: &std::path::Path,
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::Entity<SharedDocument>, String, crate::layout::PageBox) {
        let result = annotated(profile, pdf, cx);
        cx.read(|cx| {
            result
                .0
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .remember_content(u64::MAX)
        });
        result
    }

    #[gpui::test]
    fn a_choice_made_before_the_opening_witness_is_checkpointed_without_another_edit(
        cx: &mut gpui::TestAppContext,
    ) {
        use futures::FutureExt as _;
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        let (doc, revision, _) = annotated(&dir.path().join("profile"), &pdf, cx);
        let (done, witness) = oneshot::channel();
        cx.update(|cx| {
            doc.update(cx, |d, cx| {
                d.start_scan_review(None, &revision);
                d.opening_witness = Some(witness.shared());
                assert!(d.edit_scan(3, |o| o.edit_page(3, |p| p.excluded = true), cx));
            })
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let d = doc.read(cx);
            assert!(d.scan_checkpoint().is_none());
            d.edits.as_ref().unwrap().remember_opening(1);
        });
        done.send(()).unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let (digest, pages) = doc.read(cx).scan_checkpoint().unwrap();
            assert_eq!(digest, crate::preview_cache::hash_file(&pdf).unwrap());
            assert!(
                SharedDocument::decode_scan(&pages, Options::default())
                    .unwrap()
                    .page(3)
                    .excluded
            );
        });
    }

    #[gpui::test]
    fn restoring_an_old_book_outside_the_sample_cannot_exclude_a_page(
        cx: &mut gpui::TestAppContext,
    ) {
        review_rewritten_book(true, cx);
    }

    #[gpui::test]
    fn a_fresh_review_cannot_label_a_rewritten_book(cx: &mut gpui::TestAppContext) {
        review_rewritten_book(false, cx);
    }

    fn review_rewritten_book(restoring: bool, cx: &mut gpui::TestAppContext) {
        use crate::store::drill::testing;
        use std::io::{Seek, SeekFrom, Write};
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("book.pdf");
        let mut file = fs::File::create(&pdf).unwrap();
        file.set_len(8 << 20).unwrap();
        let checkpoint = excluded_checkpoint(&pdf);
        // The sample reads 64 KiB at each of 64 evenly spaced offsets.
        let change = |file: &mut fs::File, byte| {
            file.seek(SeekFrom::Start(96 << 10)).unwrap();
            file.write_all(&[byte]).unwrap();
        };
        change(&mut file, 1);
        drop(file);
        let modified = fs::metadata(&pdf).unwrap().modified().unwrap();
        let sample = crate::pilot_edit::sample_file(&mut fs::File::open(&pdf).unwrap()).unwrap();
        let doc = cx.update(|cx| {
            install_test_session(dir.path().to_owned(), cx);
            testing::let_time_pass();
            testing::stop_clock();
            let doc = opened_and_read(&pdf, 1, cx);
            testing::clear();
            doc
        });
        let mut file = fs::File::options().write(true).open(&pdf).unwrap();
        change(&mut file, 0);
        file.set_modified(modified).unwrap();
        drop(file);
        assert_eq!(
            crate::pilot_edit::sample_file(&mut fs::File::open(&pdf).unwrap()).unwrap(),
            sample
        );
        cx.update(|cx| {
            doc.update(cx, |d, cx| {
                if !restoring {
                    // Simulate a share that cannot distinguish the two versions.
                    d.scan.on_disk.as_mut().unwrap().file = FileId::of(&pdf).unwrap();
                }
                d.start_scan_review(restoring.then_some(checkpoint), "");
                d.open_scan(3, cx);
            })
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let d = doc.read(cx);
            assert_eq!(d.scan.load_state, LoadState::Loaded);
            assert!(!d.scan.options.page(3).excluded);
        });
        if !restoring {
            cx.update(|cx| {
                doc.update(cx, |d, cx| {
                    assert!(d.edit_scan(3, |o| o.edit_page(3, |p| p.excluded = true), cx));
                    assert!(d.scan_checkpoint().is_none());
                    d.flush_scan_preferences_sync(cx);
                })
            });
            cx.run_until_parked();
            cx.read(|cx| assert!(doc.read(cx).scan_checkpoint().is_none()));
        }
    }

    #[gpui::test]
    fn equal_metadata_cannot_authorize_changed_bytes(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        let (doc, revision, _) = annotated_and_read(&dir.path().join("profile"), &pdf, cx);
        let modified = fs::metadata(&pdf).unwrap().modified().unwrap();
        let mut bytes = fs::read(&pdf).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&pdf, bytes).unwrap();
        fs::File::options()
            .write(true)
            .open(&pdf)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let checkpoint = excluded_checkpoint(&pdf);
        cx.update(|cx| {
            doc.update(cx, |d, cx| {
                // A coarse share reports the same file facts even after the in-place rewrite.
                d.scan.on_disk.as_mut().unwrap().file = FileId::of(&pdf).unwrap();
                d.start_scan_review(Some(checkpoint), &revision);
                d.open_scan(3, cx);
            })
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let d = doc.read(cx);
            assert_eq!(d.scan.load_state, LoadState::Loaded);
            assert!(!d.scan.options.page(3).excluded);
        });
    }

    #[gpui::test]
    fn returning_the_original_to_the_path_cannot_authorize_the_open_replacement(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        let original = dir.path().join("original.pdf");
        fs::write(&original, crate::whiteboard::build_blank_pdf(4)).unwrap();
        let checkpoint = excluded_checkpoint(&original);
        let (doc, revision, _) = annotated_and_read(&dir.path().join("profile"), &pdf, cx);
        fs::rename(&pdf, dir.path().join("opened.pdf")).unwrap();
        fs::rename(original, &pdf).unwrap();
        cx.update(|cx| {
            doc.update(cx, |d, cx| {
                d.start_scan_review(Some(checkpoint), &revision);
                d.open_scan(3, cx);
            })
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let d = doc.read(cx);
            assert_eq!(d.scan.load_state, LoadState::Loaded);
            assert!(!d.scan.options.page(3).excluded);
        });
    }

    #[gpui::test]
    fn a_checkpoint_after_save_follows_the_moved_page_on_reopen(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        let (doc, revision, _) = annotated_and_read(&dir.path().join("profile"), &pdf, cx);
        let checkpoint = excluded_checkpoint(&pdf);
        cx.update(|cx| {
            doc.update(cx, |d, cx| {
                d.start_scan_review(Some(checkpoint), &revision);
                d.know_scan_source(cx);
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            doc.update(cx, |d, cx| {
                d.commit_moved(
                    crate::history::pages::PageMap::move_pages(3, &[2], 0).unwrap(),
                    cx,
                );
                fs::write(
                    &pdf,
                    [fs::read(&pdf).unwrap().as_slice(), b"% reordered"].concat(),
                )
                .unwrap();
                d.advance_generation(None);
                d.scan_file_saved(
                    Receipt {
                        witness: witness::path_fact(&pdf).unwrap().unwrap(),
                        sha256: crate::preview_cache::hash_file(&pdf).ok(),
                    },
                    cx,
                );
            })
        });
        cx.run_until_parked();
        let next = cx.update(|cx| {
            let saved = doc.read(cx).scan_checkpoint().unwrap();
            let next = opened_and_read(&pdf, u64::MAX, cx);
            next.update(cx, |d, cx| {
                d.start_scan_review(Some(saved), "");
                d.open_scan(3, cx);
            });
            next
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let o = &next.read(cx).scan.options;
            assert!(o.page(1).excluded);
            assert!(!o.page(3).excluded);
        });
    }

    #[gpui::test]
    fn a_readable_replacement_after_open_releases_the_pending_review(
        cx: &mut gpui::TestAppContext,
    ) {
        for (replace, identical) in [(false, false), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let pdf = dir.path().join("scan.pdf");
            let (doc, revision, _) = annotated_and_read(&dir.path().join("profile"), &pdf, cx);
            let checkpoint = excluded_checkpoint(&pdf);
            if replace {
                fs::rename(&pdf, dir.path().join("old.pdf")).unwrap();
            }
            if identical {
                fs::copy(dir.path().join("old.pdf"), &pdf).unwrap();
            } else {
                fs::write(&pdf, crate::whiteboard::build_blank_pdf(4)).unwrap();
            }
            cx.update(|cx| {
                doc.update(cx, |d, cx| {
                    d.start_scan_review(Some(checkpoint), &revision);
                    d.open_scan(if identical { 3 } else { 4 }, cx);
                })
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let d = doc.read(cx);
                assert_eq!(d.scan.load_state, LoadState::Loaded);
                assert_eq!(d.scan.options.page(3).excluded, identical);
                assert_eq!(d.scan.on_disk.as_ref().unwrap().file.revision, revision);
                assert!(!d.scan_geometry_held(cx));
            });
        }
    }

    // Windows refuses to move a folder with an open file in it, so it cannot act out a lost drive this way.
    #[cfg(not(windows))]
    #[gpui::test]
    fn unavailable_review_blocks_run_and_retry_restores_the_exclusion(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let drive = dir.path().join("drive");
        fs::create_dir(&drive).unwrap();
        let pdf = drive.join("scan.pdf");
        let (doc, revision, _) = annotated_and_read(&dir.path().join("profile"), &pdf, cx);
        let checkpoint = excluded_checkpoint(&pdf);
        let hidden = dir.path().join("offline");
        fs::rename(&drive, &hidden).unwrap();
        cx.update(|cx| {
            doc.update(cx, |d, cx| {
                d.start_scan_review(Some(checkpoint.clone()), &revision);
                d.open_scan(3, cx);
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            doc.update(cx, |d, cx| {
                assert!(d.scan_verification_failed());
                assert_eq!(d.scan_checkpoint(), Some(checkpoint));
                assert_eq!(
                    d.start_scan_run(None, [].into(), gpui::WeakEntity::new_invalid(), None, cx),
                    Err("scanCleanup.runDisabled.loadingChoices")
                );
                assert!(!d.scan.has_queued_run());
            })
        });
        fs::rename(hidden, &drive).unwrap();
        cx.update(|cx| doc.update(cx, |d, cx| d.open_scan(3, cx)));
        cx.run_until_parked();
        cx.read(|cx| assert!(doc.read(cx).scan.options.page(3).excluded));
    }

    #[gpui::test]
    fn save_before_opening_cleanup_carries_the_verified_checkpoint(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (profile, pdf) = (dir.path().join("profile"), dir.path().join("scan.pdf"));
        let (document, revision, page) = annotated_and_read(&profile, &pdf, cx);
        let checkpoint = excluded_checkpoint(&pdf);
        cx.update(|cx| {
            document.update(cx, |doc, _| {
                doc.start_scan_review(Some(checkpoint), &revision)
            })
        });
        let ticket = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                let save = crate::workspace::document::FailedSave::Save;
                doc.begin_save(save, &revision, Arc::from([page]), cx)
                    .unwrap()
                    .unwrap()
            })
        });
        cx.run_until_parked();
        // Written over in place: the handle of the opened file reads the new bytes.
        let saved = [fs::read(&pdf).unwrap().as_slice(), b"% a note"].concat();
        fs::write(&pdf, saved).unwrap();
        cx.update(|cx| {
            document.update(cx, |doc, cx| doc.finish_save(ticket.run(), cx).unwrap());
        });
        cx.run_until_parked();
        cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
        cx.run_until_parked();
        cx.read(|cx| assert!(document.read(cx).scan.options.page(3).excluded));
    }

    /// The hash of the old file is known when the Save ends, so the choices follow at once, also where
    /// nothing can read the old bytes any more.
    #[gpui::test]
    fn a_save_knows_the_replaced_file_before_it_ends(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (profile, pdf) = (dir.path().join("profile"), dir.path().join("scan.pdf"));
        let (document, revision, page) = annotated(&profile, &pdf, cx);
        let ticket = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                let save = crate::workspace::document::FailedSave::Save;
                doc.begin_save(save, &revision, Arc::from([page]), cx)
                    .unwrap()
                    .unwrap()
            })
        });
        cx.run_until_parked();
        // Written over in place: the handle of the opened file reads the new bytes.
        let saved = [fs::read(&pdf).unwrap().as_slice(), b"% a note"].concat();
        fs::write(&pdf, saved).unwrap();
        cx.update(|cx| {
            document.update(cx, |doc, cx| doc.finish_save(ticket.run(), cx).unwrap());
        });
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [2]);
    }

    /// Delete the middle page or turn it, then save before opening cleanup.
    /// The replacement file owns only what is still present, while the open
    /// document can undo the change and save all three pages again.
    #[gpui::test]
    fn save_before_loading_keeps_the_missing_pages_own_zone_for_undo(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::pages::PageMap;
        for change in [
            PageMap::delete(3, &[1]).unwrap(),
            PageMap::touch(3, &[1]).unwrap(),
        ] {
            for (undo_first, failed) in [(false, false), (false, true), (true, false)] {
                let dir = tempfile::tempdir().unwrap();
                let (profile, pdf) = (dir.path().join("profile"), dir.path().join("scan.pdf"));
                let (document, ..) = annotated(&profile, &pdf, cx);
                let working = working_copy(dir.path(), &pdf);
                let path = preferences::path(&profile);
                let hash = crate::preview_cache::hash_file(&pdf).unwrap();
                let mut saved: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                let overrides = &mut saved["documentOverrides"][hash]["review"]["overrides"];
                overrides["3"] = overrides["2"].clone();
                overrides["2"] = json!({"rotationDegrees":0, "layoutOverride":"auto",
                    "excluded":false, "manualSplit":null,
                    "manualZones":{"picture":[],"fill":[{"rotationDegrees":0,"points":[
                        {"xNormalized":0.1,"yNormalized":0.2},
                        {"xNormalized":0.6,"yNormalized":0.2},
                        {"xNormalized":0.6,"yNormalized":0.5}]}]}});
                fs::write(&path, saved.to_string()).unwrap();
                let middle = stored_page(&profile, &pdf, 2);
                let last = stored_page(&profile, &pdf, 3);
                assert_eq!(middle.manual_zones.fill.len(), 1);
                assert!(last.excluded);
                if failed {
                    let aside = profile.join("aside");
                    fs::rename(&path, &aside).unwrap();
                    fs::create_dir(&path).unwrap();
                    cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
                    cx.run_until_parked();
                    cx.read(|cx| assert_eq!(document.read(cx).scan.load_state, LoadState::Failed));
                    fs::remove_dir(&path).unwrap();
                    fs::rename(aside, &path).unwrap();
                }
                let publish = |doc: &mut SharedDocument,
                               pages,
                               label: &[u8],
                               cx: &mut Context<SharedDocument>| {
                    let mut bytes = crate::whiteboard::build_blank_pdf(pages as usize);
                    bytes.extend_from_slice(label);
                    let new = dir.path().join("new.pdf");
                    fs::write(&new, bytes).unwrap();
                    fs::rename(&new, &pdf).unwrap();
                    doc.advance_generation(None);
                    doc.scan_file_saved(
                        Receipt {
                            witness: witness::path_fact(&pdf).unwrap().unwrap(),
                            sha256: crate::preview_cache::hash_file(&pdf).ok(),
                        },
                        cx,
                    );
                };
                let step = |doc: &mut SharedDocument, map, cx: &mut Context<SharedDocument>| {
                    doc.working = Some(working.clone());
                    doc.commit_step(map, Some(7), cx);
                };
                let pages = change.next_count();
                cx.update(|cx| {
                    document.update(cx, |doc, cx| {
                        step(doc, change.clone(), cx);
                        publish(doc, pages, b"% changed", cx);
                        if undo_first {
                            step(doc, change.invert(), cx);
                        }
                    })
                });
                cx.run_until_parked();
                // No deleted page or old drawing is serialized as a surviving page.
                assert_eq!(stored_page(&profile, &pdf, pages), last);
                assert!(stored_page(&profile, &pdf, 2).manual_zones.fill.is_empty());
                cx.update(|cx| {
                    document.update(cx, |doc, cx| {
                        doc.open_scan(if undo_first { 3 } else { pages }, cx);
                        if undo_first {
                            doc.edit_scan(
                                3,
                                |options| options.edit_page(2, |page| page.excluded = true),
                                cx,
                            );
                        }
                    })
                });
                cx.run_until_parked();
                cx.update(|cx| {
                    document.update(cx, |doc, cx| {
                        assert_eq!(doc.scan.load_state, LoadState::Loaded);
                        if undo_first {
                            assert!(doc.scan.options.page(2).excluded);
                            assert_eq!(doc.scan.options.page(2).manual_zones, middle.manual_zones);
                            doc.step_scan(3, false, cx);
                        } else {
                            assert_eq!(doc.scan.options.page(pages), last);
                            assert!(doc.scan.options.page(2).manual_zones.fill.is_empty());
                            step(doc, change.invert(), cx);
                        }
                        assert_eq!(doc.scan.options.page(2), middle);
                        assert_eq!(doc.scan.options.page(3), last);
                        publish(doc, 3, b"% restored", cx);
                        doc.flush_scan_preferences_sync(cx);
                    })
                });
                cx.run_until_parked();
                assert_eq!(stored_page(&profile, &pdf, 2), middle);
                assert_eq!(stored_page(&profile, &pdf, 3), last);
                let reopened = cx.update(|cx| restored(&pdf, cx));
                cx.update(|cx| reopened.update(cx, |doc, cx| doc.open_scan(3, cx)));
                cx.run_until_parked();
                cx.read(|cx| {
                    let options = &reopened.read(cx).scan.options;
                    assert_eq!(options.page(2), middle);
                    assert_eq!(options.page(3), last);
                });
            }
        }
    }

    /// Choices that could not be read, or that a flush did not wait for, still follow a Save.
    fn save_with_unread_choices(is_unreadable: bool, flush: bool, cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (profile, pdf) = (dir.path().join("profile"), dir.path().join("scan.pdf"));
        let (document, revision, page) = annotated(&profile, &pdf, cx);
        if is_unreadable {
            // A folder in its place cannot be read as a file on any system.
            let settings = preferences::path(&profile);
            fs::rename(&settings, profile.join("aside")).unwrap();
            fs::create_dir(&settings).unwrap();
            cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
            cx.run_until_parked();
            cx.read(|cx| {
                assert_eq!(document.read(cx).scan.load_state, LoadState::Failed);
            });
            if flush {
                cx.update(|cx| {
                    document.update(cx, |doc, cx| {
                        doc.edit_scan(
                            3,
                            |options| options.edit_page(3, |page| page.excluded = true),
                            cx,
                        );
                    })
                });
                cx.run_until_parked();
                cx.read(|cx| assert_eq!(document.read(cx).scan.load_state, LoadState::Failed));
            }
            fs::remove_dir(&settings).unwrap();
            fs::rename(profile.join("aside"), &settings).unwrap();
        }
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                if !is_unreadable {
                    doc.open_scan(3, cx);
                    doc.edit_scan(
                        3,
                        |options| options.edit_page(3, |page| page.excluded = true),
                        cx,
                    );
                }
                if flush {
                    doc.flush_scan_preferences_sync(cx);
                    assert!(doc.scan.choices_due.is_some());
                }
                let save = crate::workspace::document::FailedSave::Save;
                let ticket = doc
                    .begin_save(save, &revision, Arc::from([page]), cx)
                    .unwrap()
                    .unwrap();
                let saved = [fs::read(&pdf).unwrap().as_slice(), b"% a note"].concat();
                fs::write(dir.path().join("new.pdf"), saved).unwrap();
                fs::rename(dir.path().join("new.pdf"), &pdf).unwrap();
                doc.finish_save(ticket.run(), cx).unwrap();
            });
        });
        cx.run_until_parked();
        cx.update(|cx| document.update(cx, |doc, cx| doc.open_scan(3, cx)));
        cx.run_until_parked();
        let expected: &[u32] = if flush { &[2, 3] } else { &[2] };
        cx.read(|cx| {
            let options = &document.read(cx).scan.options;
            let shown: Vec<u32> = (1..=3).filter(|p| options.page(*p).excluded).collect();
            assert_eq!(shown, expected);
        });
        cx.update(|cx| document.update(cx, |doc, cx| doc.flush_scan_preferences_sync(cx)));
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), expected);
    }

    #[gpui::test]
    fn choices_that_could_not_be_read_follow_a_save(cx: &mut gpui::TestAppContext) {
        save_with_unread_choices(true, false, cx);
    }

    #[gpui::test]
    fn choices_that_a_flush_did_not_wait_for_follow_a_save(cx: &mut gpui::TestAppContext) {
        save_with_unread_choices(false, true, cx);
    }

    #[gpui::test]
    fn a_general_flush_after_a_failed_read_still_loads_the_document(cx: &mut gpui::TestAppContext) {
        save_with_unread_choices(true, true, cx);
    }

    /// The margins are 9 in general and 12 for this file. While its choices are still being read, a flush
    /// shows the general ones; an edit takes them to the default, and a Save replaces the file.
    #[gpui::test]
    fn an_edit_back_to_a_default_outlasts_a_save_before_the_choices_arrive(
        cx: &mut gpui::TestAppContext,
    ) {
        save_during_general_flush(false, cx);
    }

    #[gpui::test]
    fn undo_after_writing_edits_before_the_replacement_read_returns_to_the_document(
        cx: &mut gpui::TestAppContext,
    ) {
        save_during_general_flush(true, cx);
    }

    fn save_during_general_flush(write_first: bool, cx: &mut gpui::TestAppContext) {
        use crate::{history::pages::PageMap, scan::settings::Margins};

        let dir = tempfile::tempdir().unwrap();
        let (profile, pdf) = (dir.path().join("profile"), dir.path().join("scan.pdf"));
        let (document, ..) = annotated(&profile, &pdf, cx);
        let settings = preferences::path(&profile);
        let hash = crate::preview_cache::hash_file(&pdf).unwrap();
        let mut stored: serde_json::Value =
            serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        stored["settings"]["marginsMm"] = json!(Margins::all(9.));
        stored["documentOverrides"][hash]["marginsMm"] = json!(Margins::all(12.));
        fs::write(&settings, stored.to_string()).unwrap();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.open_scan(3, cx);
                let exclude = |options: &mut Options| {
                    options.edit_page(1, |page| page.excluded = true);
                };
                doc.edit_scan(3, exclude, cx);
                doc.flush_scan_preferences_sync(cx);
                assert!(doc.scan.choices_due.is_some());
                assert_eq!(doc.scan.options.margins_mm, Margins::all(9.));
                for margins in [Margins::all(7.), Margins::default()] {
                    doc.edit_scan(3, |options| options.margins_mm = margins, cx);
                }
                // Page 2 goes last, then the Save ends before the read does.
                doc.commit_moved(PageMap::move_pages(3, &[1], 3).unwrap(), cx);
                let saved = [fs::read(&pdf).unwrap().as_slice(), b"% saved"].concat();
                fs::write(dir.path().join("new.pdf"), saved).unwrap();
                fs::rename(dir.path().join("new.pdf"), &pdf).unwrap();
                let receipt = Receipt {
                    witness: witness::path_fact(&pdf).unwrap().unwrap(),
                    sha256: crate::preview_cache::hash_file(&pdf).ok(),
                };
                doc.advance_generation(None);
                doc.scan_file_saved(receipt, cx);
                if write_first {
                    // The replacement read waits for both the carry and the newer edits.
                    doc.flush_scan_preferences_sync(cx);
                }
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                let excluded = |options: &Options| -> Vec<u32> {
                    (1..=3).filter(|p| options.page(*p).excluded).collect()
                };
                assert_eq!(doc.scan.choices_due, None);
                assert_eq!(doc.scan.options.margins_mm, Margins::default());
                assert_eq!(excluded(&doc.scan.options), [1, 3]);
                doc.flush_scan_preferences_sync(cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(stored_exclusions(&profile, &pdf), [1, 3]);
        let hash = crate::preview_cache::hash_file(&pdf).unwrap();
        let saved = preferences::load(&profile, preferences::now_ms()).unwrap();
        let own = saved.document_options(&hash).unwrap();
        assert_eq!(own.margins_mm, Margins::default());
        // Undo goes back over both edits to what is stored for this file, not to the general margins.
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                for margins in [7., 12.] {
                    doc.step_scan(3, false, cx);
                    assert_eq!(doc.scan.options.margins_mm, Margins::all(margins));
                }
                doc.step_scan(3, false, cx);
                assert!(!doc.scan.options.page(1).excluded);
                assert!(doc.scan.options.page(3).excluded);
            });
        });
    }

    /// Two Saves in a row, the second at `second`, while a write holds back what the first one stores.
    /// Returns what is stored for the file of each in the end.
    fn save_twice_at_once(second: &str, cx: &mut gpui::TestAppContext) -> [Vec<u32>; 2] {
        use crate::history::pages::PageMap;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        let opened = crate::whiteboard::build_blank_pdf(3);
        fs::write(&pdf, &opened).unwrap();
        write_review_choices(&profile, &pdf);
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            let grant = Grant::acquire(pdf.clone()).unwrap();
            let edits = PilotEdit::new(pdf.clone(), None);
            cx.new(|cx| {
                let mut document = SharedDocument::new(pdf.clone(), revision, Some(edits), cx);
                document.scan_review = "continuing".into();
                document.adopt_grant(&grant);
                document
            })
        });
        let (release, held) = oneshot::channel();
        let holding = cx.update(|cx| session::scan_write_started(pdf.clone(), None, held, cx));
        // What a Save leaves: a new file at the name, and the receipt of what it wrote.
        let save = |path: &std::path::Path, note: &str, cx: &mut gpui::TestAppContext| {
            let bytes = [opened.as_slice(), note.as_bytes()].concat();
            fs::write(dir.path().join("new.pdf"), bytes).unwrap();
            fs::rename(dir.path().join("new.pdf"), path).unwrap();
            let receipt = Receipt {
                witness: witness::path_fact(path).unwrap().unwrap(),
                sha256: crate::preview_cache::hash_file(path).ok(),
            };
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.set_test_destination(path.to_owned());
                    doc.advance_generation(None);
                    doc.scan_file_saved(receipt, cx);
                });
            });
            cx.run_until_parked();
        };
        save(&pdf, "% one", cx);
        assert!(stored_exclusions(&profile, &pdf).is_empty(), "held back");
        // Page 2 goes last between the Saves.
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.commit_moved(PageMap::move_pages(3, &[1], 3).unwrap(), cx);
            });
        });
        let target = dir.path().join(second);
        save(&target, "% one, two", cx);
        let _ = release.send(true);
        cx.update(|cx| session::scan_write_ended(holding, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(document.read(cx).scan.not_stored, None);
        });
        [&pdf, &target].map(|path| stored_exclusions(&profile, path))
    }

    #[gpui::test]
    fn a_second_save_before_the_choices_moved_still_takes_them(cx: &mut gpui::TestAppContext) {
        assert_eq!(save_twice_at_once("scan.pdf", cx), [[3], [3]]);
    }

    #[gpui::test]
    fn a_save_as_before_the_choices_moved_still_takes_them(cx: &mut gpui::TestAppContext) {
        assert_eq!(save_twice_at_once("copy.pdf", cx), [[2], [3]]);
    }

    #[gpui::test]
    fn queued_run_prevents_duplicate_start_and_cancels_cleanly(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();

        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            let edits = PilotEdit::new(pdf.clone(), None);
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
        });

        let weak = gpui::WeakEntity::new_invalid();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                let (basis, lease) = doc.scan_basis().unwrap();
                let edits = doc.edits.clone().unwrap();
                let output_edits = edits.output_edits([].into());
                // Queue a run while detection has not finished yet.
                let serial = doc.scan.admit_run();
                doc.scan.queue_run(QueuedRun {
                    serial,
                    pages: None,
                    source: weak.clone(),
                    options: doc.scan.options.clone(),
                    basis,
                    lease,
                    output_edits,
                    edits,
                });
                assert!(doc.scan.has_queued_run());
                // A second start while queued must be refused as already running.
                assert_eq!(
                    doc.start_scan_run(None, [].into(), weak.clone(), None, cx),
                    Err("scanCleanup.errors.alreadyRunning")
                );
                // Stopping cancels the queued run cleanly and records RunEnd::Stopped.
                doc.stop_scan_run(cx);
                assert!(!doc.scan.has_queued_run());
                assert_eq!(doc.scan.ran, Some(RunEnd::Stopped));
            });
        });
    }

    #[gpui::test]
    fn queued_run_releases_lease_on_stop_or_generation_change_and_refuses_replaced_source(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            history::pages::PageMap,
            layout::PageBox,
            scan::job::{Layout, PageRecord, Records},
        };

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("source.pdf");
        let generated_src = dir.path().join("working.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        fs::write(&generated_src, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let page = PageBox {
            view_box: [0.0, 0.0, 595.0, 842.0],
            rotation: 0,
            user_unit: 1.0,
        };

        // 1. Working-copy lease is held while queued and released immediately on Stop.
        let store_stop = crate::store::Store::open(&dir.path().join("store-stop")).unwrap();
        let base_edits = PilotEdit::new(pdf.clone(), Some(store_stop));
        let working_edits = base_edits
            .generated(dir.path().join("working-stop.pdf"), &generated_src)
            .unwrap();
        let doc_stop = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            crate::workspace::document::recovered(
                dir.path().join("working-stop.pdf"),
                working_edits,
                Default::default(),
                cx,
            )
        });
        cx.update(|cx| {
            doc_stop.update(cx, |doc, cx| {
                let (basis, _) = doc.scan_basis().unwrap();
                let backing_file = basis.input.clone();
                assert!(backing_file.exists());
                doc.scan.begin(basis, 1);
                doc.start_scan_run(
                    None,
                    [page].into(),
                    gpui::WeakEntity::new_invalid(),
                    None,
                    cx,
                )
                .unwrap();
                assert!(
                    doc.scan
                        .queued_run
                        .as_ref()
                        .and_then(|q| q.lease.lease.as_ref())
                        .is_some(),
                    "queued run must hold the admitted working read lease"
                );
                // Stopping releases the queued run's lease before retiring the document.
                doc.stop_scan_run(cx);
                assert!(!doc.scan.has_queued_run());
                assert_eq!(doc.scan.ran, Some(RunEnd::Stopped));
                doc.working = None;
                doc.edits.as_ref().unwrap().retire(true).unwrap();
                assert!(
                    !backing_file.exists(),
                    "stopping a queued run must release its lease so the retired file is removed"
                );
            });
        });

        // 2. Advancing document generation immediately drops the queued run, releases its lease,
        // and records the changed-source refusal.
        let store_gen = crate::store::Store::open(&dir.path().join("store-gen")).unwrap();
        let working_edits = PilotEdit::new(pdf.clone(), Some(store_gen))
            .generated(dir.path().join("working-gen.pdf"), &generated_src)
            .unwrap();
        let doc_gen = cx.update(|cx| {
            crate::workspace::document::recovered(
                dir.path().join("working-gen.pdf"),
                working_edits,
                Default::default(),
                cx,
            )
        });
        cx.update(|cx| {
            doc_gen.update(cx, |doc, cx| {
                let (basis, _) = doc.scan_basis().unwrap();
                let backing_file = basis.input.clone();
                doc.scan.begin(basis, 1);
                doc.start_scan_run(
                    None,
                    [page].into(),
                    gpui::WeakEntity::new_invalid(),
                    None,
                    cx,
                )
                .unwrap();
                assert!(doc.scan.has_queued_run());
                doc.commit_moved(PageMap::identity(1), cx);
                assert!(!doc.scan.has_queued_run());
                assert_eq!(
                    doc.scan.ran,
                    Some(RunEnd::Failed("scanCleanup.documentChangedBeforeRun", None))
                );
                doc.working = None;
                doc.edits.as_ref().unwrap().retire(true).unwrap();
                assert!(
                    !backing_file.exists(),
                    "generation change must drop the queued lease immediately"
                );
            });
        });

        // 3. Clean disk source replaced while detection is held is refused at settlement.
        let replaceable = dir.path().join("replaceable.pdf");
        fs::write(&replaceable, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let rev_before = crate::engine::file_revision(&replaceable).unwrap();
        let doc_disk = cx.update(|cx| {
            let edits = PilotEdit::new(replaceable.clone(), None);
            cx.new(|cx| {
                SharedDocument::new(replaceable.clone(), rev_before.clone(), Some(edits), cx)
            })
        });
        cx.update(|cx| {
            doc_disk.update(cx, |doc, cx| {
                let (basis, _) = doc.scan_basis().unwrap();
                let serial = doc.scan.begin(basis.clone(), 1).serial;
                doc.start_scan_run(
                    None,
                    [page].into(),
                    gpui::WeakEntity::new_invalid(),
                    Some(&rev_before),
                    cx,
                )
                .unwrap();
                assert!(doc.scan.has_queued_run());
                // Replace the file on disk while detection is held.
                fs::write(&replaceable, crate::whiteboard::build_blank_pdf(2)).unwrap();
                let records = Records::for_test(
                    dir.path(),
                    basis,
                    doc.scan.options.detection_signature(),
                    vec![PageRecord {
                        page: 1,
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
                    }],
                );
                assert!(doc.finish_scan_detection(serial, Ok(records), cx));
                assert!(doc.scan.run.is_none());
                assert_eq!(
                    doc.scan.ran,
                    Some(RunEnd::Failed("scanCleanup.documentChangedBeforeRun", None))
                );
            });
        });
    }

    fn single_record(p: u32) -> job::PageRecord {
        job::PageRecord {
            page: p,
            layout: job::Layout::Single,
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
        }
    }

    #[gpui::test]
    fn turn_restore_single_runs_whole_and_identifies_only_the_pages_own_crop(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::scan::{
            findings::{self, FindingAnswer, SizeWarnings, flagged_pages},
            job::Records,
            settings::{CopyScope, Half, Rect},
        };
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("cover.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(2)).unwrap();
        let page = crate::layout::PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        cx.update(|cx| {
            install_test_session(dir.path().into(), cx);
            opened(&pdf, cx).update(cx, |doc, cx| {
                doc.edits = Some(PilotEdit::new(pdf.clone(), None));
                doc.scan.load_state = LoadState::Loaded;
                let o = &mut doc.scan.options;
                o.edit_page(1, |p| {
                    p.manual_content_boxes.left = Some(Rect {
                        rotation_degrees: 0,
                        x_normalized: 0.05,
                        y_normalized: 0.1,
                        width_normalized: 0.2,
                        height_normalized: 0.8,
                    })
                });
                o.copy_page_to_scope(1, 2, &[], CopyScope::All);
                o.edit_page(2, |p| {
                    p.manual_content_boxes.left.as_mut().unwrap().x_normalized = 0.08
                });
                o.edit_all_pages(|p| p.rotate_to(180));
                let (basis, _) = doc.scan_basis().unwrap();
                let serial = doc.scan.begin(basis.clone(), 2).serial;
                let records = Records::for_test(
                    dir.path(),
                    basis,
                    doc.scan.options.detection_signature(),
                    (1..=2)
                        .map(|p| job::PageRecord {
                            rotation: 180,
                            ..single_record(p)
                        })
                        .collect(),
                );
                doc.start_scan_run(
                    None,
                    [page; 2].into(),
                    gpui::WeakEntity::new_invalid(),
                    None,
                    cx,
                )
                .unwrap();
                assert!(doc.finish_scan_detection(serial, Ok(records), cx));
                let run = doc
                    .scan
                    .run
                    .as_ref()
                    .expect("a single cover cannot block the book");
                assert_eq!(run.pages, vec![1, 2]);
                assert!(run.options.page(2).manual_content_boxes.is_empty());
                let records = doc.scan.current(doc.generation).unwrap();
                assert_eq!(
                    flagged_pages(2, Some(records), &run.options, &SizeWarnings::default()),
                    vec![2]
                );
                let record = records.page(2);
                let mark = findings::for_page(&run.options, 2, record, None)[0];
                assert_eq!(
                    findings::answers(mark, record, None),
                    vec![FindingAnswer::CheckCrop(Half::Full)]
                );
                let mut uncropped = run.options.clone();
                uncropped.crop = false;
                assert!(
                    flagged_pages(2, Some(records), &uncropped, &SizeWarnings::default())
                        .is_empty()
                );
                doc.stop_scan_run(cx);
                doc.scan.edit(|o| {
                    o.edit_page(2, |p| {
                        p.manual_content_boxes.full = Some(Rect {
                            rotation_degrees: 180,
                            x_normalized: 0.1,
                            y_normalized: 0.1,
                            width_normalized: 0.8,
                            height_normalized: 0.8,
                        });
                    })
                });
                assert!(
                    flagged_pages(
                        2,
                        Some(doc.scan.current(doc.generation).unwrap()),
                        &doc.scan.options,
                        &SizeWarnings::default()
                    )
                    .is_empty()
                );
                let (basis, _) = doc.scan_basis().unwrap();
                let serial = doc.scan.begin(basis.clone(), 2).serial;
                let records = Records::for_test(
                    dir.path(),
                    basis,
                    doc.scan.options.detection_signature(),
                    (1..=2)
                        .map(|p| job::PageRecord {
                            rotation: 180,
                            layout: job::Layout::Spread,
                            cut: Some(0.4),
                            ..single_record(p)
                        })
                        .collect(),
                );
                assert!(doc.scan.settle(serial, Ok(records)));
                let crop = doc.scan.options.page(2).manual_content_boxes.right.unwrap();
                assert!((crop.x_normalized - 0.32).abs() < 1e-12);
            });
        });
    }

    #[gpui::test]
    fn queued_run_freezes_settings_across_edits_while_waiting(cx: &mut gpui::TestAppContext) {
        use crate::{layout::PageBox, scan::job::Records};

        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("queued-freeze.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(2)).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let page = PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        let document = cx.update(|cx| {
            install_test_session(dir.path().into(), cx);
            let store = crate::store::Store::open(&dir.path().join("store")).unwrap();
            let edits = PilotEdit::new(pdf.clone(), Some(store));
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
        });

        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.scan.load_state = LoadState::Loaded;
                doc.scan.options.margins_mm = Margins::all(8.0);
                let frozen_options = doc.scan.options.clone();
                let (basis, _) = doc.scan_basis().unwrap();
                let detecting = doc.scan.begin(basis.clone(), 2);
                let detect_serial = detecting.serial;
                let detect_stop = detecting.stop.clone();

                doc.start_scan_run(
                    None,
                    [page, page].into(),
                    gpui::WeakEntity::new_invalid(),
                    Some(&revision),
                    cx,
                )
                .unwrap();
                assert!(doc.scan.has_queued_run());

                // A margin-only live edit changes the frame, not the queued detection or settings.
                doc.edit_scan(2, |o| o.set_document_margins(Margins::all(15.0)), cx);
                assert_eq!(
                    doc.scan.options.detection_signature(),
                    frozen_options.detection_signature()
                );
                assert_ne!(
                    crate::scan::job::matched_size_signature(&doc.scan.options),
                    crate::scan::job::matched_size_signature(&frozen_options)
                );
                assert_eq!(
                    doc.scan.queued_run.as_ref().unwrap().options,
                    frozen_options
                );
                assert!(!detect_stop.stopped());

                assert_eq!(doc.scan.detecting.as_ref().unwrap().serial, detect_serial);

                // A later exclusion and layout edit still changes what the live panel must detect.
                doc.edit_scan(
                    2,
                    |o| {
                        o.edit_page(2, |p| p.excluded = true);
                        o.layout_mode = LayoutMode::ForceSingle;
                    },
                    cx,
                );

                // The queued run's detection must stay alive for the started settings.
                assert!(!detect_stop.stopped());
                assert_eq!(
                    doc.scan.queued_run.as_ref().unwrap().options,
                    frozen_options
                );

                // Settling detection starts the queued run with the frozen settings and page list.
                let frozen_records = || {
                    Records::for_test(
                        dir.path(),
                        basis.clone(),
                        frozen_options.detection_signature(),
                        vec![single_record(1), single_record(2)],
                    )
                };
                let queued = doc.running_jobs()[0].0;
                assert!(doc.finish_scan_detection(detect_serial, Ok(frozen_records()), cx));
                let run = doc.scan.run.as_ref().expect("queued run launched");
                assert_eq!(doc.running_jobs()[0].0, queued, "it is still the same job");
                assert_eq!(run.options, frozen_options);
                assert_eq!(run.pages, vec![1, 2]);
                // Live panel choices remain what the user edited.
                assert_eq!(doc.scan.options.margins_mm, Margins::all(15.0));
                assert!(doc.scan.options.page(2).excluded);
                doc.stop_scan_run(cx);
                doc.stop_scan_detection(cx);

                // Detection that measured a cancelled run's settings is followed by the review's own.
                let serial = doc.scan.begin(basis.clone(), 2).serial;
                assert!(doc.finish_scan_detection(serial, Ok(frozen_records()), cx));
                assert!(doc.scan.detecting.is_some());
                doc.stop_scan_detection(cx);
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn page_edit_leaves_the_preferences_and_general_edit_merges_over_stored_profile(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf_a = dir.path().join("a.pdf");
        let pdf_b = dir.path().join("b.pdf");
        fs::write(&pdf_a, b"%PDF-1.4 a").unwrap();
        fs::write(&pdf_b, b"%PDF-1.4 b").unwrap();

        let (doc_a, doc_b) = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            (opened(&pdf_a, cx), restored(&pdf_b, cx))
        });
        cx.update(|cx| {
            doc_a.update(cx, |doc, cx| doc.open_scan(2, cx));
            doc_b.update(cx, |doc, cx| doc.open_scan(2, cx));
        });
        cx.run_until_parked();

        // Document A changes binarization to Wolf and flushes.
        let mut flush_a = cx.update(|cx| {
            doc_a.update(cx, |doc, cx| {
                doc.edit_scan(2, |o| o.binarization = Binarization::Wolf, cx);
                doc.flush_scan_preferences(cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(flush_a.try_recv().unwrap(), Some(true));
        let stored = preferences::load(&profile, 3_000.0).unwrap().preferences;
        assert_eq!(stored.binarization, Binarization::Wolf);

        // Document B makes a page-only edit (rotate page 1) -> must not overwrite A's Wolf
        // binarization on flush.
        let mut flush_b_page = cx.update(|cx| {
            doc_b.update(cx, |doc, cx| {
                doc.edit_scan(2, |o| o.edit_page(1, |p| p.rotate_to(90)), cx);
                assert!(doc.scan.pending_prefs_patch.is_empty());
                doc.flush_scan_preferences(cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(flush_b_page.try_recv().unwrap(), Some(true));
        let stored = preferences::load(&profile, 3_000.0).unwrap().preferences;
        assert_eq!(stored.binarization, Binarization::Wolf);

        // Document B changes a different general preference (crop = false) -> merges only crop
        // over disk, preserving A's Wolf binarization.
        let mut flush_b_crop = cx.update(|cx| {
            doc_b.update(cx, |doc, cx| {
                doc.edit_scan(2, |o| o.crop = false, cx);
                assert!(doc.scan.has_pending_prefs());
                doc.flush_scan_preferences(cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(flush_b_crop.try_recv().unwrap(), Some(true));
        let stored = preferences::load(&profile, 3_000.0).unwrap().preferences;
        assert_eq!(stored.binarization, Binarization::Wolf);
        assert!(!stored.crop);
    }

    #[gpui::test]
    fn cleanup_after_cancel_detection_starts_fresh_detection_and_runs(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            layout::PageBox,
            scan::job::{Layout, PageRecord, Records},
        };

        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("cancel-then-run.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let page = PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        let document = cx.update(|cx| {
            install_test_session(dir.path().into(), cx);
            let store = crate::store::Store::open(&dir.path().join("store")).unwrap();
            let edits = PilotEdit::new(pdf.clone(), Some(store));
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
        });

        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.scan.load_state = LoadState::Loaded;
                let (basis, _) = doc.scan_basis().unwrap();
                let first_serial = doc.scan.begin(basis.clone(), 1).serial;
                // Cancel detection while worker is still exiting (detecting stays Some with stop=true).
                doc.stop_scan_detection(cx);
                assert!(doc.scan.detecting.as_ref().unwrap().stop.stopped());

                // Immediately press Clean up -> must start a fresh detection and keep run queued.
                doc.start_scan_run(
                    None,
                    [page].into(),
                    gpui::WeakEntity::new_invalid(),
                    Some(&revision),
                    cx,
                )
                .unwrap();
                assert!(doc.scan.has_queued_run());
                let second = doc
                    .scan
                    .detecting
                    .as_ref()
                    .expect("fresh detection started");
                assert_ne!(second.serial, first_serial);
                assert!(!second.stop.stopped());
                let second_serial = second.serial;

                // Late Stopped from cancelled first detection is ignored; queue stays intact.
                assert!(!doc.finish_scan_detection(first_serial, Err(Ended::Stopped), cx));
                assert!(doc.scan.has_queued_run());
                assert_eq!(doc.scan.ran, None);

                // Fresh detection settles Ready -> queued cleanup launches.
                let records = Records::for_test(
                    dir.path(),
                    basis,
                    doc.scan.options.detection_signature(),
                    vec![PageRecord {
                        page: 1,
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
                    }],
                );
                assert!(doc.finish_scan_detection(second_serial, Ok(records), cx));
                assert!(doc.scan.run.is_some());
                doc.stop_scan_run(cx);
                doc.stop_scan_detection(cx);
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn stop_after_adoption_opens_the_finished_scan(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("cancel-before-accept.pdf");
        let generated_src = dir.path().join("cleaned-output.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        fs::write(&generated_src, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();

        let document = cx.update(|cx| {
            install_test_session(dir.path().into(), cx);
            let store = crate::store::Store::open(&dir.path().join("store")).unwrap();
            let edits = PilotEdit::new(pdf.clone(), Some(store));
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
        });

        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                let edits = doc.edits.clone().unwrap();
                let target_name = dir.path().join("cancel-before-accept — cleaned.pdf");
                let made = edits
                    .generated(target_name.clone(), &generated_src)
                    .expect("generated candidate");
                let backing_file = made.ocr_basis().expect("candidate file exists").input;
                assert!(backing_file.exists());

                let serial = doc.scan.begin_run(vec![1], doc.scan.options.clone()).serial;
                // User cancels after worker already built `made` and queued Ran::Done.
                doc.stop_scan_run(cx);
                doc.end_scan_run(
                    serial,
                    doc.generation,
                    Ok((made, job::Summary::default(), target_name)),
                    false,
                    gpui::WeakEntity::new_invalid(),
                    cx,
                );

                assert!(doc.scan.output.is_some());
                assert!(matches!(doc.scan.ran, Some(RunEnd::Opened(_))));
                assert!(backing_file.exists());
            });
        });
    }

    #[gpui::test]
    fn cancel_of_queued_scan_cleanup_answers_behind_three_held_folder_calls(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            layout::PageBox,
            scan::job::{Layout, PageRecord, Records},
        };

        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let store_dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("doc4.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let page = PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        let document = cx.update(|cx| {
            install_test_session(store_dir.path().into(), cx);
            let store = crate::store::Store::open(&store_dir.path().join("store")).unwrap();
            let edits = PilotEdit::new(pdf.clone(), Some(store));
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
        });

        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                let (basis, _lease) = doc.scan_basis().unwrap();
                assert!(basis.file_revision.is_some());
                let serial = doc.scan.begin(basis.clone(), 1).serial;
                let records = Records::for_test(
                    store_dir.path(),
                    basis,
                    doc.scan.options.detection_signature(),
                    vec![PageRecord {
                        page: 1,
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
                    }],
                );
                assert!(doc.finish_scan_detection(serial, Ok(records), cx));
            });
        });

        let mut guard =
            crate::jobs::files::testing::Guard::new(4, std::time::Duration::from_secs(3600));
        for n in 1..=3 {
            guard.hold(dir.path().join(format!("{n}.pdf")));
        }

        for round in 0..3 {
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.start_scan_run(
                        None,
                        [page].into(),
                        gpui::WeakEntity::new_invalid(),
                        None,
                        cx,
                    )
                    .unwrap();
                    assert!(doc.scan.run.is_some());
                    assert_eq!(guard.waiting_count(), 1);
                    doc.stop_scan_run(cx);
                    assert!(
                        doc.scan.run.is_none(),
                        "Cancel of a queued cleanup must settle Running immediately (round {round})"
                    );
                    assert_eq!(doc.scan.ran, Some(RunEnd::Stopped));
                });
            });
            assert_eq!(
                guard.waiting_count(),
                0,
                "cancelled scan cleanup must be removed from the queue before held calls release (round {round})"
            );
        }

        guard.release();
        std::thread::sleep(std::time::Duration::from_millis(50));
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = document.read(cx);
            assert!(doc.scan.output.is_none());
            assert_eq!(doc.scan.ran, Some(RunEnd::Stopped));
        });
    }

    fn synthetic_gray_pdf(pages: &[(u32, u32, f64, f64, &[u8])]) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let push_obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &[u8]| {
            offsets.push(out.len());
            out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        };
        let kids: Vec<String> = (0..pages.len())
            .map(|i| format!("{} 0 R", 3 + i * 3))
            .collect();
        push_obj(
            &mut out,
            &mut offsets,
            1,
            b"<< /Type /Catalog /Pages 2 0 R >>",
        );
        push_obj(
            &mut out,
            &mut offsets,
            2,
            format!(
                "<< /Type /Pages /Count {} /Kids [{}] >>",
                pages.len(),
                kids.join(" ")
            )
            .as_bytes(),
        );
        for (i, &(w_px, h_px, w_pt, h_pt, gray)) in pages.iter().enumerate() {
            let page_id = 3 + i * 3;
            let content_id = page_id + 1;
            let img_id = page_id + 2;
            push_obj(
                &mut out,
                &mut offsets,
                page_id,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w_pt} {h_pt}] \
                     /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>"
                )
                .as_bytes(),
            );
            let stream = format!("q {w_pt} 0 0 {h_pt} 0 0 cm /Im0 Do Q");
            push_obj(
                &mut out,
                &mut offsets,
                content_id,
                format!(
                    "<< /Length {} >>\nstream\n{stream}\nendstream",
                    stream.len()
                )
                .as_bytes(),
            );
            let mut img_obj = format!(
                "<< /Type /XObject /Subtype /Image /Width {w_px} /Height {h_px} \
                 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n",
                gray.len()
            )
            .into_bytes();
            img_obj.extend_from_slice(gray);
            img_obj.extend_from_slice(b"\nendstream");
            push_obj(&mut out, &mut offsets, img_id, &img_obj);
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for &off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }

    fn make_spread(w: usize, h: usize) -> Vec<u8> {
        let mut pixels = vec![250u8; w * h];
        let half = w / 2;
        for y in 0..h {
            for dx in 0..6 {
                let x = half.saturating_sub(3) + dx;
                if x < w {
                    pixels[y * w + x] = 205;
                }
            }
        }
        for side in 0..2 {
            let x0 = side * half + 30;
            let x1 = (side + 1) * half - 30;
            let mut y = 40;
            while y + 6 < h - 40 {
                for dy in 0..4 {
                    for x in x0..x1 {
                        if (x / 6) % 5 != 0 {
                            pixels[(y + dy) * w + x] = 18;
                        }
                    }
                }
                y += 14;
            }
        }
        pixels
    }

    type RenderedPage = ((f64, f64), Vec<u8>);
    fn render_output(output_path: &std::path::Path) -> Vec<RenderedPage> {
        let sizes = crate::engine::read_page_sizes(output_path).unwrap();
        let basis = Basis {
            input: output_path.to_path_buf(),
            file_revision: None,
            copy_of: None,
            generation: 0,
        };
        let supervisor = jobs::app().unwrap();
        let raw_opts = Options::default();
        sizes
            .pages
            .iter()
            .enumerate()
            .map(|(idx, page)| {
                let img = job::preview_raw(
                    &supervisor,
                    1,
                    &job::PreviewRequest {
                        basis: &basis,
                        options: &raw_opts,
                        records: None,
                        page: idx as u32 + 1,
                    },
                    &jobs::Stop::default(),
                )
                .unwrap();
                ((page.width_points, page.height_points), img.into_raw())
            })
            .collect()
    }

    fn assert_same_pdf(label: &str, actual: &[RenderedPage], expected: &[RenderedPage]) {
        assert_eq!(actual.len(), expected.len(), "{label}: page count");
        for (idx, ((aw, ah), a_px)) in actual.iter().enumerate() {
            let ((ew, eh), e_px) = &expected[idx];
            assert!(
                (aw - ew).abs() < 0.01 && (ah - eh).abs() < 0.01,
                "{label} page {}: size ({aw:.2}, {ah:.2}) != ({ew:.2}, {eh:.2})",
                idx + 1
            );
            let diffs = a_px.iter().zip(e_px.iter()).filter(|(a, b)| a != b).count();
            assert_eq!(
                (a_px.len(), diffs),
                (e_px.len(), 0),
                "{label} page {}: {diffs} channel diffs",
                idx + 1
            );
        }
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn stable_021_auto_book_matches_clean_preview_and_written_pages(cx: &mut gpui::TestAppContext) {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        cx.executor().allow_parking();
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("spread.pdf");
        let spread = make_spread(600, 400);
        fs::write(
            &input,
            synthetic_gray_pdf(&[(600, 400, 288., 192., &spread)]),
        )
        .unwrap();
        let file = FileId::of(&input).unwrap();
        let basis = Basis {
            input: input.clone(),
            file_revision: Some(file.revision.clone()),
            generation: 0,
            copy_of: None,
        };
        let hash = crate::preview_cache::hash_file(&input).unwrap();
        let supervisor = jobs::app().unwrap();
        let stop = jobs::Stop::default();
        let stable = root.path().join("stable");
        fs::create_dir(&stable).unwrap();
        let mut old = Options::default();
        old.edit_page(1, |p| {
            p.manual_split = Some(crate::scan::settings::Split {
                x_normalized: 0.494,
                rotation_degrees: 0,
            });
            p.manual_content_boxes.left = Some(crate::scan::settings::Rect {
                rotation_degrees: 0,
                x_normalized: 0.12,
                y_normalized: 0.12,
                width_normalized: 0.3,
                height_normalized: 0.5,
            });
        });
        // 0.2.1 omitted layoutMode for Auto and kept a separate compressed record table.
        let used = preferences::now_ms() - 6. * 86_400_000.;
        let settings = json!({"schemaVersion":2, "settings":preferences::preferences_value(&old),
            "documentOverrides": {hash.clone(): {"lastUsedAtMs":used, "overrides":old.page_overrides}}});
        fs::write(preferences::path(&stable), settings.to_string()).unwrap();
        let prior = job::detect(
            &supervisor,
            1,
            basis.clone(),
            &old,
            &stop,
            None,
            &mut |_, _| {},
        )
        .unwrap();
        let header = json!({"document":hash, "engine":crate::preview_cache::hash_file(supervisor.engine()).unwrap(),
            "detection":old.detection_signature(), "calibration":old.calibration_signature(),
            "matched_size":job::matched_size_signature(&old), "report":{"pageCount":1}});
        let mut compressed = ZlibEncoder::new(Vec::new(), Compression::fast());
        writeln!(compressed, "{header}").unwrap();
        compressed
            .write_all(&fs::read(prior.path()).unwrap())
            .unwrap();
        let cache = json!({hash.clone(): {"lastUsedAtMs":used, "data":STANDARD.encode(compressed.finish().unwrap())}});
        let old_cache = stable.join("scan-detections.json");
        fs::write(&old_cache, cache.to_string()).unwrap();

        let run = |profile: std::path::PathBuf, cx: &mut gpui::TestAppContext| {
            fs::create_dir_all(&profile).unwrap();
            let doc = cx.update(|cx| {
                install_test_session(profile.clone(), cx);
                let doc = opened(&input, cx);
                doc.update(cx, |d, cx| d.open_scan(1, cx));
                doc
            });
            cx.run_until_parked();
            let options = cx.read(|cx| {
                let d = doc.read(cx);
                assert_eq!(d.scan.load_state, LoadState::Loaded);
                d.scan.options.clone()
            });
            assert_eq!(options.page(1), Options::default().page(1));
            let source = job::DetectionSource {
                profile,
                file: file.clone(),
                count: 1,
                sha256: None,
            };
            let records = job::detect(
                &supervisor,
                1,
                basis.clone(),
                &options,
                &stop,
                Some(source),
                &mut |_, _| {},
            )
            .unwrap();
            let page = records.page(1).unwrap();
            let preview =
                job::preview(&supervisor, 1, &basis, &options, Some(&records), 1, &stop).unwrap();
            assert_eq!(preview.outputs.len(), 2);
            let images = preview
                .outputs
                .into_iter()
                .map(|p| p.image)
                .collect::<Vec<_>>();
            let cleanup = job::Cleanup {
                storage: jobs::Storage::Resume,
                basis: &basis,
                output_edits: None,
                options: &options,
                records: &records,
                pages: None,
            };
            let saved = job::convert(&supervisor, 1, cleanup, &stop, &mut |_| {}).unwrap();
            assert_eq!(saved.summary.output_pages, 2);
            (
                page.cut,
                page.content.clone(),
                images,
                render_output(&saved.output.path),
            )
        };
        let clean = run(root.path().join("clean"), cx);
        let reopened = run(stable, cx);
        assert_eq!(fs::read_to_string(old_cache).unwrap(), cache.to_string());
        assert_eq!(reopened.0, clean.0);
        assert_eq!(reopened.1, clean.1);
        assert!(reopened.2 == clean.2);
        assert_same_pdf("stable-auto", &reopened.3, &clean.3);
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn hand_edits_and_the_moment_of_the_press_keep_same_cleaned_pdf(cx: &mut gpui::TestAppContext) {
        use crate::{
            layout::PageBox,
            scan::settings::{OutputMode, Rect},
        };

        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let make_single = |w: usize, h: usize| -> Vec<u8> {
            let mut pixels = vec![250u8; w * h];
            let mut y = 44;
            while y + 6 < h - 44 {
                for dy in 0..4 {
                    for x in 34..(w - 34) {
                        if (x / 7) % 5 != 0 {
                            pixels[(y + dy) * w + x] = 18;
                        }
                    }
                }
                y += 14;
            }
            pixels
        };
        let single = make_single(300, 400);
        let spread = make_spread(600, 400);
        let pdf_bytes = synthetic_gray_pdf(&[
            (300, 400, 144.0, 192.0, &single),
            (600, 400, 288.0, 192.0, &spread),
        ]);
        let pdf = dir.path().join("synthetic.pdf");
        fs::write(&pdf, &pdf_bytes).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let page_boxes: std::sync::Arc<[PageBox]> = [
            PageBox {
                view_box: [0.0, 0.0, 144.0, 192.0],
                rotation: 0,
                user_unit: 1.0,
            },
            PageBox {
                view_box: [0.0, 0.0, 288.0, 192.0],
                rotation: 0,
                user_unit: 1.0,
            },
        ]
        .into();

        let manual_crop = Rect {
            rotation_degrees: 0,
            x_normalized: 0.12,
            y_normalized: 0.12,
            width_normalized: 0.35,
            height_normalized: 0.35,
        };

        /// When "Clean up" is pressed.
        #[derive(Clone, Copy, PartialEq)]
        enum Press {
            AtOnce,
            Halfway,
            Checked,
            /// The workspace closed while pages were checked and opened again.
            Reopened,
        }

        let run_scenario = |label: &str,
                            before_detect: &dyn Fn(&mut Options),
                            during_detect: Option<&dyn Fn(&mut Options)>,
                            after_detect: Option<&dyn Fn(&mut Options)>,
                            press: Press,
                            chosen: Option<Vec<u32>>|
         -> (job::Summary, Vec<RenderedPage>) {
            let store_dir = dir.path().join(format!("store-{label}"));
            let profile_dir = dir.path().join(format!("profile-{label}"));
            fs::create_dir_all(&profile_dir).unwrap();
            let document = cx.update(|cx| {
                install_test_session(profile_dir.clone(), cx);
                let store = crate::store::Store::open(&store_dir).unwrap();
                let edits = PilotEdit::new(pdf.clone(), Some(store));
                cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
            });
            let detect_serial = cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    doc.scan.load_state = LoadState::Loaded;
                    doc.scan.options = Options {
                        output_mode: OutputMode::Bw,
                        ..Default::default()
                    };
                    before_detect(&mut doc.scan.options);
                    doc.ensure_scan_detection(2, cx);
                    let serial = doc
                        .scan
                        .detecting
                        .as_ref()
                        .expect("detection started")
                        .serial;
                    if let Some(edit) = during_detect {
                        doc.edit_scan(2, |o| edit(o), cx);
                        let active = doc
                            .scan
                            .detecting
                            .as_ref()
                            .expect("detection stays active across hand edit");
                        assert_eq!(
                            active.serial, serial,
                            "{label}: in-flight hand edit must detect 0 pages again"
                        );
                        assert!(!active.stop.stopped());
                    }
                    serial
                })
            });
            if press == Press::Reopened {
                cx.update(|cx| {
                    document.update(cx, |doc, cx| {
                        let view = gpui::WeakEntity::new_invalid();
                        doc.leave_scan(&view, cx);
                        assert!(
                            doc.scan.detecting.is_none(),
                            "{label}: leaving stops checking"
                        );
                        doc.enter_scan(view, 2, cx);
                        let again = doc.scan.detecting.as_ref().expect("checking starts again");
                        assert_ne!(again.serial, detect_serial);
                    });
                });
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                cx.run_until_parked();
                let done = cx.read(|cx| {
                    let detecting = document.read(cx).scan.detecting.as_ref();
                    match press {
                        Press::AtOnce => true,
                        Press::Halfway => detecting.is_none_or(|d| d.done > 0),
                        Press::Checked | Press::Reopened => detecting.is_none(),
                    }
                });
                if done {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "{label}: timed out waiting for detection"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    assert!(
                        doc.scan.current(doc.generation).is_some()
                            || matches!(press, Press::AtOnce | Press::Halfway),
                        "{label}: detection settled (serial {detect_serial})"
                    );
                    if let Some(edit) = after_detect {
                        doc.edit_scan(2, |o| edit(o), cx);
                        assert!(
                            doc.scan.detecting.is_none(),
                            "{label}: settled hand edit must detect 0 pages again"
                        );
                        assert!(doc.scan.current(doc.generation).is_some());
                    }
                    doc.start_scan_run(
                        chosen.clone(),
                        page_boxes.clone(),
                        gpui::WeakEntity::new_invalid(),
                        Some(&revision),
                        cx,
                    )
                    .unwrap();
                });
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                cx.run_until_parked();
                let finished = cx.read(|cx| {
                    let doc = document.read(cx);
                    doc.scan.run.is_none() && !doc.scan.has_queued_run()
                });
                if finished {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "{label}: timed out waiting for cleanup"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let (summary, output_path) = cx.read(|cx| {
                let doc = document.read(cx);
                let summary = match &doc.scan.ran {
                    Some(RunEnd::Opened(summary)) => summary.clone(),
                    other => panic!("{label}: expected Opened, got {other:?}"),
                };
                let out_doc = doc.scan.output.as_ref().expect("pending output");
                let path = out_doc.document.read(cx).view_path();
                (summary, path)
            });
            (summary, render_output(&output_path))
        };

        let noop = |_: &mut Options| {};
        let set_crop = |o: &mut Options| {
            o.edit_page(1, |p| p.manual_content_boxes.full = Some(manual_crop));
        };
        let clear_crop = |o: &mut Options| {
            o.edit_page(1, |p| p.manual_content_boxes.full = None);
        };
        let set_excl = |o: &mut Options| {
            o.edit_page(2, |p| p.excluded = true);
        };
        let clear_excl = |o: &mut Options| {
            o.edit_page(2, |p| p.excluded = false);
        };

        let (plain_sum, plain_pdf) = run_scenario("plain", &noop, None, None, Press::Checked, None);
        assert_eq!(plain_sum.output_pages, 3);

        // Settled edits: crop -> detect -> clear, and exclude -> detect -> include.
        let (_, crop_settled) = run_scenario(
            "crop-settled",
            &set_crop,
            None,
            Some(&clear_crop),
            Press::Checked,
            None,
        );
        assert_same_pdf("crop-settled", &crop_settled, &plain_pdf);
        let (_, excl_settled) = run_scenario(
            "excl-settled",
            &set_excl,
            None,
            Some(&clear_excl),
            Press::Checked,
            None,
        );
        assert_same_pdf("excl-settled", &excl_settled, &plain_pdf);

        // In-flight edits while detection runs.
        let (_, crop_inflight) = run_scenario(
            "crop-inflight",
            &set_crop,
            Some(&clear_crop),
            None,
            Press::Checked,
            None,
        );
        assert_same_pdf("crop-inflight", &crop_inflight, &plain_pdf);
        let (_, excl_inflight) = run_scenario(
            "excl-inflight",
            &set_excl,
            Some(&clear_excl),
            None,
            Press::Checked,
            None,
        );
        assert_same_pdf("excl-inflight", &excl_inflight, &plain_pdf);

        // The output is the same whenever the button is pressed, for the document and for a part.
        for (label, press) in [
            ("at-once", Press::AtOnce),
            ("halfway", Press::Halfway),
            ("reopened", Press::Reopened),
        ] {
            let (_, pressed) = run_scenario(label, &noop, None, None, press, None);
            assert_same_pdf(label, &pressed, &plain_pdf);
        }
        let (part_sum, part_pdf) =
            run_scenario("part", &noop, None, None, Press::Checked, Some(vec![2]));
        assert_eq!(part_sum.output_pages, 2);
        let (_, part_at_once) = run_scenario(
            "part-at-once",
            &noop,
            None,
            None,
            Press::AtOnce,
            Some(vec![2]),
        );
        assert_same_pdf("part-at-once", &part_at_once, &part_pdf);

        // Controls where manual crop and exclusion stay.
        let (crop_stays_sum, crop_stays_pdf) =
            run_scenario("crop-stays", &set_crop, None, None, Press::Checked, None);
        assert_eq!(crop_stays_sum.output_pages, 3);
        assert_ne!(crop_stays_pdf[0].1, plain_pdf[0].1);

        let (excl_stays_sum, excl_stays_pdf) =
            run_scenario("excl-stays", &set_excl, None, None, Press::Checked, None);
        assert_eq!(excl_stays_sum.output_pages, 1);
        assert_eq!(excl_stays_sum.excluded_pages, 1);
        assert_eq!(excl_stays_pdf.len(), 1);
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn cold_and_warm_runs_use_the_annotations_from_when_run_was_pressed(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            layout::PageBox,
            pilot_edit::NoteDraft,
            scan::settings::{LayoutMode, OutputMode},
        };

        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let mut pixels = vec![250u8; 300 * 400];
        for y in (44..350).step_by(16) {
            for dy in 0..4 {
                for x in 36..264 {
                    if (x / 7) % 5 != 0 {
                        pixels[(y + dy) * 300 + x] = 18;
                    }
                }
            }
        }
        let pdf_bytes = synthetic_gray_pdf(&[(300, 400, 144.0, 192.0, &pixels)]);
        let pdf = dir.path().join("annotated.pdf");
        fs::write(&pdf, &pdf_bytes).unwrap();
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let page = PageBox {
            view_box: [0.0, 0.0, 144.0, 192.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let page_boxes: std::sync::Arc<[PageBox]> = [page].into();

        let run_case = |label: &str, warm: bool| -> Vec<String> {
            let store_dir = dir.path().join(format!("store-{label}"));
            let profile_dir = dir.path().join(format!("profile-{label}"));
            fs::create_dir_all(&profile_dir).unwrap();
            let document = cx.update(|cx| {
                install_test_session(profile_dir.clone(), cx);
                let store = crate::store::Store::open(&store_dir).unwrap();
                let mut edits = PilotEdit::new(pdf.clone(), Some(store));
                edits.import(Vec::new(), &revision).unwrap();
                let mut before = NoteDraft::sticky(0, page, [30.0, 40.0], "#ffc400").unwrap();
                before.text = "Before Run".into();
                edits.accept_sticky(before).unwrap();
                cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
            });

            let options = Options {
                output_mode: OutputMode::Bw,
                layout_mode: LayoutMode::ForceSingle,
                crop: false,
                ..Default::default()
            };
            let basis = cx.read(|cx| document.read(cx).scan_basis().unwrap().0);
            let real_records = job::detect(
                &jobs::app().unwrap(),
                1,
                basis.clone(),
                &options,
                &jobs::Stop::default(),
                None,
                &mut |_, _| {},
            )
            .expect("detect records");

            let held_serial = cx.update(|cx| {
                document.update(cx, |doc, _| {
                    doc.scan.load_state = LoadState::Loaded;
                    doc.scan.options = options.clone();
                    let serial = doc.scan.begin(basis.clone(), 1).serial;
                    if warm {
                        assert!(doc.scan.settle(serial, Ok(real_records)));
                        None
                    } else {
                        Some((serial, real_records))
                    }
                })
            });

            let generation_before = cx.update(|cx| {
                document.update(cx, |doc, cx| {
                    let gen_before = doc.generation;
                    doc.start_scan_run(
                        None,
                        page_boxes.clone(),
                        gpui::WeakEntity::new_invalid(),
                        Some(&revision),
                        cx,
                    )
                    .unwrap();
                    if warm {
                        assert!(doc.scan.run.is_some());
                    } else {
                        assert!(doc.scan.has_queued_run());
                    }

                    // Commit a second sticky note after Run was pressed; generation stays unchanged.
                    let mut edits = doc.edits.clone().unwrap();
                    let mut after = NoteDraft::sticky(0, page, [80.0, 120.0], "#4da6ff").unwrap();
                    after.text = "After Run".into();
                    edits.accept_sticky(after).unwrap();
                    doc.set_edits("tab-1", edits, cx);
                    assert_eq!(doc.generation, gen_before);
                    gen_before
                })
            });

            if let Some((serial, records)) = held_serial {
                cx.update(|cx| {
                    document.update(cx, |doc, cx| {
                        assert_eq!(doc.generation, generation_before);
                        assert!(doc.finish_scan_detection(serial, Ok(records), cx));
                        assert!(doc.scan.run.is_some());
                    });
                });
            }

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                cx.run_until_parked();
                let finished = cx.read(|cx| {
                    let doc = document.read(cx);
                    doc.scan.run.is_none() && !doc.scan.has_queued_run()
                });
                if finished {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "{label}: timed out waiting for cleanup"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }

            let output_path = cx.read(|cx| {
                let doc = document.read(cx);
                match &doc.scan.ran {
                    Some(RunEnd::Opened(_)) => {}
                    other => panic!("{label}: expected Opened, got {other:?}"),
                }
                doc.scan
                    .output
                    .as_ref()
                    .expect("pending output")
                    .document
                    .read(cx)
                    .view_path()
            });
            let mut texts: Vec<String> = PilotEdit::read_annotations(&output_path)
                .unwrap()
                .into_iter()
                .filter_map(|e| e.fields["contents"].as_str().map(str::to_owned))
                .collect();
            texts.sort();
            texts
        };

        let warm_notes = run_case("warm", true);
        let cold_notes = run_case("cold", false);
        assert_eq!(warm_notes, vec!["Before Run".to_owned()]);
        assert_eq!(
            cold_notes, warm_notes,
            "cold queued run must use the same annotations from when Run was pressed as warm run"
        );
    }

    #[test]
    fn scan_cleanup_reports_temporary_and_app_disk_full_instead_of_generic_io() {
        #[cfg(unix)]
        let enospc = std::io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = std::io::Error::from_raw_os_error(112);
        let options = Options::default();
        assert_eq!(
            failure(
                &crate::engine::Error::new("io", format!("write failed: {enospc}")),
                &options
            ),
            "errors.disk.full"
        );
        assert_eq!(
            failure(
                &crate::engine::Error::new("temporary-disk-full", "scratch full"),
                &options
            ),
            "errors.disk.temporaryFull"
        );
        assert_eq!(
            failure(&crate::engine::Error::new("io", "generic error"), &options),
            "scanCleanup.errors.io"
        );
        assert_eq!(
            store_failure_key(
                &crate::engine::Error::new("app-disk-full", "store full").with_reason(
                    crate::engine::UserReason::AppDiskFull(std::path::PathBuf::from("/app/data"))
                )
            ),
            "errors.disk.appFull"
        );
        assert_eq!(
            store_failure_key(&crate::engine::Error::new("store", "other")),
            "scanCleanup.errors.io"
        );
    }

    fn install_test_window(
        profile: std::path::PathBuf,
        cx: &mut gpui::TestAppContext,
    ) -> crate::workspace::window::WorkspaceHandle {
        cx.update(|cx| {
            let options = session::tests::test_session(cx);
            session::tests::use_profile(Some(profile), cx);
            crate::workspace::window::open(
                options,
                vec![crate::workspace::window::Seed::blank()],
                None,
                cx,
            );
        });
        cx.run_until_parked();
        cx.read(|cx| session::workspaces(cx)[0])
    }

    fn stored_exclusions_for(
        profile: &std::path::Path,
        pdf: &std::path::Path,
        pages: u32,
    ) -> Vec<u32> {
        let hash = crate::preview_cache::hash_file(pdf).unwrap();
        let now = preferences::now_ms();
        let options = preferences::load(profile, now)
            .unwrap()
            .document_options(&hash)
            .unwrap_or_default();
        (1..=pages)
            .filter(|page| options.page(*page).excluded)
            .collect()
    }

    fn hold_scan_writes(path: &std::path::Path, cx: &mut App) -> (oneshot::Sender<bool>, u64) {
        let (release, held) = oneshot::channel();
        let serial = session::scan_write_started(path.to_path_buf(), None, held, cx);
        (release, serial)
    }

    fn release_scan_writes((release, serial): (oneshot::Sender<bool>, u64), cx: &mut App) {
        let _ = release.send(true);
        session::scan_write_ended(serial, cx);
    }

    fn block_preferences(profile: &std::path::Path) {
        let settings = preferences::path(profile);
        let aside = profile.join("aside");
        if settings.is_file() {
            fs::rename(&settings, &aside).unwrap();
            fs::create_dir(&settings).unwrap();
        }
    }

    fn unblock_preferences(profile: &std::path::Path) {
        let settings = preferences::path(profile);
        let aside = profile.join("aside");
        if settings.is_dir() {
            fs::remove_dir(&settings).unwrap();
            fs::rename(&aside, &settings).unwrap();
        }
    }

    fn exhaust_write_retries(cx: &mut gpui::TestAppContext) {
        cx.run_until_parked();
        for attempt in 0..PREFS_RETRY_MAX {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(
                    PREFS_RETRY_BASE_MS << attempt,
                ));
            cx.run_until_parked();
        }
    }

    fn expected_choices_not_stored_title(cx: &mut gpui::TestAppContext) -> String {
        cx.read(|cx| {
            cx.global::<crate::shell::settings::Settings>()
                .active
                .strings
                .text("scanCleanup.choicesNotStored.title")
                .to_owned()
        })
    }

    #[gpui::test]
    fn a_failed_first_write_leaves_its_choice_owed_to_the_next_after_close(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(4)).unwrap();
        write_review_choices(&profile, &pdf);

        let window = install_test_window(profile.clone(), cx);
        let document = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(4, cx);
            });
        });
        cx.run_until_parked();

        // Queue page 3 while the disk is blocked, then queue page 4 behind a second gate,
        // and close the last tab before either write reports back.
        block_preferences(&profile);
        let gate_1 = cx.update(|cx| hold_scan_writes(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    4,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                drop(doc.flush_scan_preferences(cx));
            });
        });
        let gate_2 = cx.update(|cx| hold_scan_writes(&pdf, cx));
        let mut second_receipt = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    4,
                    |options| options.edit_page(4, |page| page.excluded = true),
                    cx,
                );
                let receipt = doc.flush_scan_preferences(cx);
                doc.detach(false, cx);
                receipt
            })
        });
        let weak = document.downgrade();
        drop(document);
        cx.run_until_parked();
        assert!(weak.upgrade().is_none());
        assert_eq!(second_receipt.try_recv().unwrap(), None);

        // First write exhausts every retry while blocked.
        cx.update(|cx| release_scan_writes(gate_1, cx));
        exhaust_write_retries(cx);
        assert_eq!(second_receipt.try_recv().unwrap(), None);

        // Disk becomes writable before the second write runs.
        unblock_preferences(&profile);
        cx.update(|cx| release_scan_writes(gate_2, cx));
        cx.run_until_parked();

        assert_eq!(stored_exclusions_for(&profile, &pdf, 4), [2, 3, 4]);
        assert_eq!(second_receipt.try_recv().unwrap(), Some(true));
        assert!(
            cx.read(|cx| window.read(cx).unwrap().notice_texts())
                .is_empty()
        );
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_refused_final_document_write_surfaces_once_and_does_not_count_as_preserved(
        cx: &mut gpui::TestAppContext,
    ) {
        // 1. A refused final document-only write after the last tab closes reports false,
        // counts as not preserved, and surfaces one notice.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);

        let window = install_test_window(profile.clone(), cx);
        let expected_title = expected_choices_not_stored_title(cx);
        let document = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(3, cx);
            });
        });
        cx.run_until_parked();

        let gate = cx.update(|cx| hold_scan_writes(&pdf, cx));
        let mut receipt = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                let receipt = doc.flush_scan_preferences(cx);
                doc.detach(false, cx);
                receipt
            })
        });
        let weak = document.downgrade();
        drop(document);
        cx.run_until_parked();
        assert!(weak.upgrade().is_none());

        let preserved = std::rc::Rc::new(std::cell::Cell::new(None));
        cx.update(|cx| {
            let task = session::preserve(cx);
            let out = preserved.clone();
            cx.spawn(async move |_| out.set(Some(task.await))).detach();
        });
        // Replace the file bytes so the final write is refused (`NotStored::FileChanged`).
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(4)).unwrap();
        cx.update(|cx| release_scan_writes(gate, cx));
        cx.run_until_parked();

        assert_eq!(receipt.try_recv().unwrap(), Some(false));
        assert_eq!(preserved.get(), Some(false));
        assert_eq!(
            cx.read(|cx| window.read(cx).unwrap().notice_texts()),
            std::slice::from_ref(&expected_title)
        );
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();

        // 2. A blocked final write after close keeps the bounded exit and the reader's explicit
        // Quit Anyway way out, rather than waiting for a disk forever.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("blocked.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);

        let window = install_test_window(profile.clone(), cx);
        let document = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(3, cx);
            });
        });
        cx.run_until_parked();

        block_preferences(&profile);
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                doc.detach(false, cx);
            });
        });
        drop(document);
        cx.update(session::quit);
        cx.run_until_parked();
        assert!(cx.read(session::is_quitting));

        cx.executor().advance_clock(session::SCAN_WRITES_WAIT);
        cx.run_until_parked();
        assert_eq!(cx.read(session::workspaces).len(), 1);
        assert!(!cx.read(session::is_quitting));
        let has_quit_anyway = cx.read(|cx| {
            window
                .read(cx)
                .unwrap()
                .toasts()
                .read(cx)
                .item_for_test("quit-preservation-held")
                .is_some_and(|item| item.actions.iter().any(|action| action.id == "quit-anyway"))
        });
        assert!(has_quit_anyway);

        exhaust_write_retries(cx);
        assert_eq!(
            cx.read(|cx| window.read(cx).unwrap().notice_texts()),
            [expected_title]
        );

        cx.update(session::quit_anyway);
        cx.run_until_parked();
        assert!(cx.read(session::workspaces).is_empty());
    }

    #[gpui::test]
    fn queued_document_writes_table_over_outcomes_and_close_order(cx: &mut gpui::TestAppContext) {
        for first_ok in [false, true] {
            for second_ok in [false, true] {
                for close_before in [true, false] {
                    let case = format!(
                        "first_ok={first_ok}, second_ok={second_ok}, close_before={close_before}"
                    );
                    let dir = tempfile::tempdir().unwrap();
                    let profile = dir.path().join("profile");
                    fs::create_dir_all(&profile).unwrap();
                    let pdf = dir.path().join("scan.pdf");
                    fs::write(&pdf, crate::whiteboard::build_blank_pdf(4)).unwrap();
                    write_review_choices(&profile, &pdf);

                    let window = install_test_window(profile.clone(), cx);
                    let expected_title = expected_choices_not_stored_title(cx);
                    let document = cx.update(|cx| restored(&pdf, cx));
                    cx.update(|cx| {
                        document.update(cx, |doc, cx| {
                            doc.attach();
                            doc.open_scan(4, cx);
                        });
                    });
                    cx.run_until_parked();

                    if !first_ok {
                        block_preferences(&profile);
                    }
                    let gate_1 = cx.update(|cx| hold_scan_writes(&pdf, cx));
                    cx.update(|cx| {
                        document.update(cx, |doc, cx| {
                            doc.edit_scan(
                                4,
                                |options| options.edit_page(3, |page| page.excluded = true),
                                cx,
                            );
                            drop(doc.flush_scan_preferences(cx));
                        });
                    });
                    let gate_2 = cx.update(|cx| hold_scan_writes(&pdf, cx));
                    let mut receipt = cx.update(|cx| {
                        document.update(cx, |doc, cx| {
                            doc.edit_scan(
                                4,
                                |options| options.edit_page(4, |page| page.excluded = true),
                                cx,
                            );
                            doc.flush_scan_preferences(cx)
                        })
                    });

                    let mut open_doc = Some(document);
                    if close_before {
                        let document = open_doc.take().unwrap();
                        let weak = document.downgrade();
                        cx.update(|cx| document.update(cx, |doc, cx| doc.detach(false, cx)));
                        drop(document);
                        cx.run_until_parked();
                        assert!(weak.upgrade().is_none(), "{case}");
                    }

                    // Let the first write finish while the second waits at gate 2.
                    cx.update(|cx| release_scan_writes(gate_1, cx));
                    if first_ok {
                        cx.run_until_parked();
                    } else {
                        exhaust_write_retries(cx);
                    }

                    // Set disk state for the second write, start preservation, then release gate 2.
                    if second_ok {
                        unblock_preferences(&profile);
                    } else {
                        block_preferences(&profile);
                    }
                    let preserved = std::rc::Rc::new(std::cell::Cell::new(None));
                    cx.update(|cx| {
                        let task = session::preserve(cx);
                        let out = preserved.clone();
                        cx.spawn(async move |_| out.set(Some(task.await))).detach();
                    });
                    cx.update(|cx| release_scan_writes(gate_2, cx));
                    if second_ok {
                        cx.run_until_parked();
                    } else {
                        exhaust_write_retries(cx);
                    }

                    assert_eq!(receipt.try_recv().unwrap(), Some(second_ok), "{case}");
                    assert_eq!(preserved.get(), Some(second_ok), "{case}");

                    if let Some(document) = open_doc.take() {
                        cx.read(|cx| {
                            let doc = document.read(cx);
                            assert_eq!(doc.scan.document_dirty, !second_ok, "{case}");
                            assert_eq!(
                                doc.scan.not_stored,
                                (!second_ok).then_some(NotStored::Failed),
                                "{case}"
                            );
                            assert!(
                                window.read(cx).unwrap().notice_texts().is_empty(),
                                "{case}: open tab must show not_stored in foot, not a window notice"
                            );
                        });
                        cx.update(|cx| document.update(cx, |doc, cx| doc.detach(false, cx)));
                        drop(document);
                        if second_ok {
                            cx.run_until_parked();
                        } else {
                            exhaust_write_retries(cx);
                        }
                    }

                    let expected_notices = if second_ok {
                        Vec::new()
                    } else {
                        vec![expected_title]
                    };
                    assert_eq!(
                        cx.read(|cx| window.read(cx).unwrap().notice_texts()),
                        expected_notices,
                        "{case}"
                    );

                    unblock_preferences(&profile);
                    let expected_pages: &[u32] = match (first_ok, second_ok) {
                        (false, false) => &[2],
                        (false, true) => &[2, 3, 4],
                        (true, false) => &[2, 3],
                        (true, true) => &[2, 3, 4],
                    };
                    assert_eq!(
                        stored_exclusions_for(&profile, &pdf, 4),
                        expected_pages,
                        "{case}"
                    );

                    let _ = window.update(cx, |_, window, _| window.remove_window());
                    cx.run_until_parked();
                }
            }
        }
    }

    #[gpui::test]
    fn an_uncertain_directory_sync_failure_followed_by_undo_writes_the_undone_choice(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::store::drill::{Forced, testing as drill};
        use std::sync::atomic::{AtomicBool, Ordering};

        struct ClearDrill;
        impl Drop for ClearDrill {
            fn drop(&mut self) {
                drill::clear();
            }
        }
        let _clear = ClearDrill;

        // 1. Write A (exclude page 3) replaces the settings file on disk, then fails at
        // `atomic-directory-sync` on every retry. Undo of A is queued as write B, another copy
        // concurrently edits page 5 on disk, and the last tab closes before either receipt.
        // Once directory sync recovers, B must write page 3 included while keeping page 5.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(5)).unwrap();
        write_review_choices(&profile, &pdf);

        let window = install_test_window(profile.clone(), cx);
        let document = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(5, cx);
            });
        });
        cx.run_until_parked();

        let fail_sync = Arc::new(AtomicBool::new(true));
        let hook_fail = fail_sync.clone();
        drill::on("atomic-directory-sync", move || {
            if hook_fail.load(Ordering::SeqCst) {
                Err(std::io::Error::other(Forced))
            } else {
                Ok(())
            }
        });

        let gate_1 = cx.update(|cx| hold_scan_writes(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    5,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                drop(doc.flush_scan_preferences(cx));
            });
        });
        let gate_2 = cx.update(|cx| hold_scan_writes(&pdf, cx));
        let mut second_receipt = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.step_scan(5, false, cx);
                assert!(!doc.scan.options.page(3).excluded);
                let receipt = doc.flush_scan_preferences(cx);
                doc.detach(false, cx);
                receipt
            })
        });
        let weak = document.downgrade();
        drop(document);
        cx.run_until_parked();
        assert!(weak.upgrade().is_none());

        // Write A replaces the file on disk and exhausts every retry at directory sync.
        cx.update(|cx| release_scan_writes(gate_1, cx));
        exhaust_write_retries(cx);
        assert_eq!(stored_exclusions_for(&profile, &pdf, 5), [2, 3]);
        assert_eq!(second_receipt.try_recv().unwrap(), None);

        // Directory sync recovers, and another open copy writes an unrelated edit (page 5).
        fail_sync.store(false, Ordering::SeqCst);
        let hash = crate::preview_cache::hash_file(&pdf).unwrap();
        let now = preferences::now_ms();
        let other_base = preferences::load(&profile, now)
            .unwrap()
            .document_options(&hash)
            .unwrap();
        let mut other_options = other_base.clone();
        other_options.edit_page(5, |page| page.excluded = true);
        let other_write = preferences::DocumentWrite {
            review: "continuing".into(),
            path: pdf.clone(),
            file: FileId::of(&pdf).unwrap(),
            sha256: Some(hash),
            content: None,
            options: other_options,
            base: Some(other_base),
        };
        assert!(
            preferences::write_document(&profile, &other_write, now)
                .unwrap()
                .is_ok()
        );
        assert_eq!(stored_exclusions_for(&profile, &pdf, 5), [2, 3, 5]);

        cx.update(|cx| release_scan_writes(gate_2, cx));
        cx.run_until_parked();

        assert_eq!(second_receipt.try_recv().unwrap(), Some(true));
        assert_eq!(stored_exclusions_for(&profile, &pdf, 5), [2, 5]);
        assert!(
            cx.read(|cx| window.read(cx).unwrap().notice_texts())
                .is_empty()
        );
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
        drill::clear();

        // 2. If the unsynced replacement from A did not survive on disk (dropped before B runs)
        // and B did not undo A (instead adding page 4), A's edit must still remain owed to B.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("lost-rename.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(4)).unwrap();
        write_review_choices(&profile, &pdf);
        let settings_file = preferences::path(&profile);
        let before_a = fs::read(&settings_file).unwrap();

        let window = install_test_window(profile.clone(), cx);
        let document = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(4, cx);
            });
        });
        cx.run_until_parked();

        let fail_and_revert = Arc::new(AtomicBool::new(true));
        let hook_revert = fail_and_revert.clone();
        let revert_path = settings_file.clone();
        let revert_bytes = before_a.clone();
        drill::on("atomic-directory-sync", move || {
            if hook_revert.load(Ordering::SeqCst) {
                fs::write(&revert_path, &revert_bytes)?;
                Err(std::io::Error::other(Forced))
            } else {
                Ok(())
            }
        });

        let gate_1 = cx.update(|cx| hold_scan_writes(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    4,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                drop(doc.flush_scan_preferences(cx));
            });
        });
        let gate_2 = cx.update(|cx| hold_scan_writes(&pdf, cx));
        let mut second_receipt = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    4,
                    |options| options.edit_page(4, |page| page.excluded = true),
                    cx,
                );
                let receipt = doc.flush_scan_preferences(cx);
                doc.detach(false, cx);
                receipt
            })
        });
        drop(document);
        cx.run_until_parked();

        cx.update(|cx| release_scan_writes(gate_1, cx));
        exhaust_write_retries(cx);
        // Page choices live in this process, so the lost settings file does not lose them.
        assert_eq!(stored_exclusions_for(&profile, &pdf, 4), [2, 3]);

        fail_and_revert.store(false, Ordering::SeqCst);
        cx.update(|cx| release_scan_writes(gate_2, cx));
        cx.run_until_parked();

        assert_eq!(second_receipt.try_recv().unwrap(), Some(true));
        assert_eq!(stored_exclusions_for(&profile, &pdf, 4), [2, 3, 4]);
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_final_write_failure_after_the_last_window_closes_warns_the_next_window_once_and_holds_preservation(
        cx: &mut gpui::TestAppContext,
    ) {
        let preserve_now = |cx: &mut gpui::TestAppContext| -> bool {
            let preserved = std::rc::Rc::new(std::cell::Cell::new(None));
            cx.update(|cx| {
                let task = session::preserve(cx);
                let out = preserved.clone();
                cx.spawn(async move |_| out.set(Some(task.await))).detach();
            });
            cx.run_until_parked();
            preserved.get().expect("preserve settled")
        };

        // 1. Close the last window while the final write is in flight. It fails while no window is
        // open: preservation sees the failure, the next window shows the notice once, a third
        // window does not repeat it, and dismissing the notice acknowledges preservation.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("windowless.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);

        let window = install_test_window(profile.clone(), cx);
        let expected_title = expected_choices_not_stored_title(cx);
        let document = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(3, cx);
            });
        });
        cx.run_until_parked();

        let gate = cx.update(|cx| hold_scan_writes(&pdf, cx));
        let mut receipt = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                let receipt = doc.flush_scan_preferences(cx);
                doc.detach(false, cx);
                receipt
            })
        });
        drop(document);
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
        assert!(cx.read(session::workspaces).is_empty());

        // Fail the write after the last window is gone.
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(4)).unwrap();
        cx.update(|cx| release_scan_writes(gate, cx));
        cx.run_until_parked();

        assert_eq!(receipt.try_recv().unwrap(), Some(false));
        assert!(!preserve_now(cx));

        // Opening the next window displays the notice once.
        cx.update(session::reopen);
        cx.run_until_parked();
        let first_reopened = cx.read(|cx| session::workspaces(cx)[0]);
        assert_eq!(
            cx.read(|cx| first_reopened.read(cx).unwrap().notice_texts()),
            std::slice::from_ref(&expected_title)
        );
        assert!(!preserve_now(cx));

        // Opening another window does not show the same notice again.
        cx.update(|cx| {
            let options = cx.global::<session::Session>().options.clone();
            crate::workspace::window::open(
                options,
                vec![crate::workspace::window::Seed::blank()],
                None,
                cx,
            );
        });
        cx.run_until_parked();
        let all_windows = cx.read(session::workspaces);
        assert_eq!(all_windows.len(), 2);
        let second_reopened = all_windows
            .into_iter()
            .find(|handle| handle.window_id() != first_reopened.window_id())
            .unwrap();
        assert!(
            cx.read(|cx| second_reopened.read(cx).unwrap().notice_texts())
                .is_empty()
        );

        // Dismissing the notice acknowledges the failure for preservation.
        let _ = first_reopened.update(cx, |workspace, _, cx| workspace.dismiss_notice(0, cx));
        cx.run_until_parked();
        assert!(preserve_now(cx));
        for handle in cx.read(session::workspaces) {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        cx.run_until_parked();

        // 2. Quitting while windowless after a failed detached write does not silently exit: it
        // opens a window showing the notice once and holds quit with Quit Anyway.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("windowless-quit.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);

        let window = install_test_window(profile.clone(), cx);
        let document = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(3, cx);
            });
        });
        cx.run_until_parked();

        let gate = cx.update(|cx| hold_scan_writes(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                doc.detach(false, cx);
            });
        });
        drop(document);
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
        assert!(cx.read(session::workspaces).is_empty());

        fs::write(&pdf, crate::whiteboard::build_blank_pdf(4)).unwrap();
        cx.update(|cx| release_scan_writes(gate, cx));
        cx.run_until_parked();

        cx.update(session::quit);
        cx.run_until_parked();
        let open = cx.read(session::workspaces);
        assert_eq!(open.len(), 1);
        assert!(!cx.read(session::quit_ended));
        assert_eq!(
            cx.read(|cx| open[0].read(cx).unwrap().notice_texts()),
            std::slice::from_ref(&expected_title)
        );
        let has_quit_anyway = cx.read(|cx| {
            open[0]
                .read(cx)
                .unwrap()
                .toasts()
                .read(cx)
                .item_for_test("quit-preservation-held")
                .is_some_and(|item| item.actions.iter().any(|action| action.id == "quit-anyway"))
        });
        assert!(has_quit_anyway);

        cx.update(session::quit_anyway);
        cx.run_until_parked();
        assert!(cx.read(session::workspaces).is_empty());

        // 3. A later successful write for the same file supersedes a retained windowless failure.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("superseded.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);

        let window = install_test_window(profile.clone(), cx);
        let document = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(3, cx);
            });
        });
        cx.run_until_parked();

        let gate = cx.update(|cx| hold_scan_writes(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    3,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                doc.detach(false, cx);
            });
        });
        drop(document);
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();

        fs::write(&pdf, crate::whiteboard::build_blank_pdf(4)).unwrap();
        cx.update(|cx| release_scan_writes(gate, cx));
        cx.run_until_parked();
        assert!(!preserve_now(cx));

        // A later write for the same file succeeds before any window displays the stale failure.
        let document = cx.update(|cx| restored(&pdf, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(4, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    4,
                    |options| options.edit_page(4, |page| page.excluded = true),
                    cx,
                );
                drop(doc.flush_scan_preferences(cx));
                doc.detach(false, cx);
            });
        });
        drop(document);
        cx.run_until_parked();

        assert!(preserve_now(cx));
        cx.update(session::reopen);
        cx.run_until_parked();
        let reopened = cx.read(|cx| session::workspaces(cx)[0]);
        assert!(
            cx.read(|cx| reopened.read(cx).unwrap().notice_texts())
                .is_empty()
        );
        let _ = reopened.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn undoing_an_uncertain_crop_keeps_another_copys_rotation_and_writes_real_edits(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::scan::settings::{Half, Rect};
        use crate::store::drill::{Forced, testing as drill};
        use std::sync::atomic::{AtomicBool, Ordering};

        struct ClearDrill;
        impl Drop for ClearDrill {
            fn drop(&mut self) {
                drill::clear();
            }
        }
        let _clear = ClearDrill;

        let crop_a = Rect {
            rotation_degrees: 0,
            x_normalized: 0.1,
            y_normalized: 0.1,
            width_normalized: 0.8,
            height_normalized: 0.8,
        };
        let crop_c = Rect {
            rotation_degrees: 90,
            x_normalized: 0.15,
            y_normalized: 0.2,
            width_normalized: 0.6,
            height_normalized: 0.5,
        };

        // 1. Copy A changes only page 3's crop; replacement succeeds, directory sync fails on every
        // retry. Copy C (identical bytes, same hash) rotates page 3 to 90° with its own crop box.
        // Copy A then undoes its crop and excludes page 3: Copy C's 90° rotation and crop must
        // stay intact while Copy A's real change (exclusion) is written.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let bytes = crate::whiteboard::build_blank_pdf(4);
        let pdf_a = dir.path().join("copy-a.pdf");
        let pdf_c = dir.path().join("copy-c.pdf");
        fs::write(&pdf_a, &bytes).unwrap();
        fs::write(&pdf_c, &bytes).unwrap();
        write_review_choices(&profile, &pdf_a);

        let window = install_test_window(profile.clone(), cx);
        let document = cx.update(|cx| restored(&pdf_a, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(4, cx);
            });
        });
        cx.run_until_parked();

        let fail_sync = Arc::new(AtomicBool::new(true));
        let hook_fail = fail_sync.clone();
        drill::on("atomic-directory-sync", move || {
            if hook_fail.load(Ordering::SeqCst) {
                Err(std::io::Error::other(Forced))
            } else {
                Ok(())
            }
        });

        let gate_1 = cx.update(|cx| hold_scan_writes(&pdf_a, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    4,
                    |options| {
                        options.edit_page(3, |page| {
                            page.manual_content_boxes.set(Half::Full, Some(crop_a));
                        });
                    },
                    cx,
                );
                drop(doc.flush_scan_preferences(cx));
            });
        });
        cx.update(|cx| release_scan_writes(gate_1, cx));
        exhaust_write_retries(cx);

        // Directory sync recovers; Copy C rotates page 3 to 90° with its own crop box.
        fail_sync.store(false, Ordering::SeqCst);
        let hash = crate::preview_cache::hash_file(&pdf_c).unwrap();
        let now = preferences::now_ms();
        let base_c = preferences::load(&profile, now)
            .unwrap()
            .document_options(&hash)
            .unwrap();
        assert_eq!(
            base_c.page(3).manual_content_boxes.get(Half::Full),
            Some(&crop_a)
        );
        let mut options_c = base_c.clone();
        options_c.edit_page(3, |page| {
            page.rotation_degrees = 90;
            page.manual_content_boxes.set(Half::Full, Some(crop_c));
        });
        let write_c = preferences::DocumentWrite {
            review: "continuing".into(),
            path: pdf_c.clone(),
            file: FileId::of(&pdf_c).unwrap(),
            sha256: Some(hash.clone()),
            content: None,
            options: options_c,
            base: Some(base_c),
        };
        assert!(
            preferences::write_document(&profile, &write_c, now)
                .unwrap()
                .is_ok()
        );

        // Copy A undoes its crop and excludes page 3 (a real non-geometry edit).
        let mut receipt = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.step_scan(4, false, cx);
                assert_eq!(
                    doc.scan
                        .options
                        .page(3)
                        .manual_content_boxes
                        .get(Half::Full),
                    None
                );
                doc.edit_scan(
                    4,
                    |options| options.edit_page(3, |page| page.excluded = true),
                    cx,
                );
                let receipt = doc.flush_scan_preferences(cx);
                doc.detach(false, cx);
                receipt
            })
        });
        drop(document);
        cx.run_until_parked();

        assert_eq!(receipt.try_recv().unwrap(), Some(true));
        let saved = preferences::load(&profile, preferences::now_ms())
            .unwrap()
            .document_options(&hash)
            .unwrap();
        let page_3 = saved.page(3);
        assert_eq!(page_3.rotation_degrees, 90);
        assert_eq!(page_3.manual_content_boxes.get(Half::Full), Some(&crop_c));
        assert!(page_3.excluded);
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
        drill::clear();

        // 2. Positive check: when another copy changed only a non-geometry field (leaving A's
        // uncertain geometry on disk), A's Undo still clears its crop while keeping that edit.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf_a = dir.path().join("same-geom-a.pdf");
        let pdf_c = dir.path().join("same-geom-c.pdf");
        fs::write(&pdf_a, &bytes).unwrap();
        fs::write(&pdf_c, &bytes).unwrap();
        write_review_choices(&profile, &pdf_a);

        let window = install_test_window(profile.clone(), cx);
        let document = cx.update(|cx| restored(&pdf_a, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.attach();
                doc.open_scan(4, cx);
            });
        });
        cx.run_until_parked();

        let fail_sync = Arc::new(AtomicBool::new(true));
        let hook_fail = fail_sync.clone();
        drill::on("atomic-directory-sync", move || {
            if hook_fail.load(Ordering::SeqCst) {
                Err(std::io::Error::other(Forced))
            } else {
                Ok(())
            }
        });

        let gate_1 = cx.update(|cx| hold_scan_writes(&pdf_a, cx));
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.edit_scan(
                    4,
                    |options| {
                        options.edit_page(3, |page| {
                            page.manual_content_boxes.set(Half::Full, Some(crop_a));
                        });
                    },
                    cx,
                );
                drop(doc.flush_scan_preferences(cx));
            });
        });
        cx.update(|cx| release_scan_writes(gate_1, cx));
        exhaust_write_retries(cx);

        fail_sync.store(false, Ordering::SeqCst);
        let now = preferences::now_ms();
        let base_c = preferences::load(&profile, now)
            .unwrap()
            .document_options(&hash)
            .unwrap();
        let mut options_c = base_c.clone();
        options_c.edit_page(3, |page| page.excluded = true);
        let write_c = preferences::DocumentWrite {
            review: "continuing".into(),
            path: pdf_c.clone(),
            file: FileId::of(&pdf_c).unwrap(),
            sha256: Some(hash.clone()),
            content: None,
            options: options_c,
            base: Some(base_c),
        };
        assert!(
            preferences::write_document(&profile, &write_c, now)
                .unwrap()
                .is_ok()
        );

        let mut receipt = cx.update(|cx| {
            document.update(cx, |doc, cx| {
                doc.step_scan(4, false, cx);
                let receipt = doc.flush_scan_preferences(cx);
                doc.detach(false, cx);
                receipt
            })
        });
        drop(document);
        cx.run_until_parked();

        assert_eq!(receipt.try_recv().unwrap(), Some(true));
        let saved = preferences::load(&profile, preferences::now_ms())
            .unwrap()
            .document_options(&hash)
            .unwrap();
        let page_3 = saved.page(3);
        assert_eq!(page_3.rotation_degrees, 0);
        assert_eq!(page_3.manual_content_boxes.get(Half::Full), None);
        assert!(page_3.excluded);
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn dismissing_an_old_scan_failure_notice_does_not_clear_a_newer_failure(
        cx: &mut gpui::TestAppContext,
    ) {
        let preserve_now = |cx: &mut gpui::TestAppContext| -> bool {
            let preserved = std::rc::Rc::new(std::cell::Cell::new(None));
            cx.update(|cx| {
                let task = session::preserve(cx);
                let out = preserved.clone();
                cx.spawn(async move |_| out.set(Some(task.await))).detach();
            });
            cx.run_until_parked();
            preserved.get().expect("preserve settled")
        };

        let trigger_detached_failure =
            |pdf: &std::path::Path, pages: u32, next_pages: u32, cx: &mut gpui::TestAppContext| {
                let document = cx.update(|cx| restored(pdf, cx));
                cx.update(|cx| {
                    document.update(cx, |doc, cx| {
                        doc.attach();
                        doc.open_scan(pages, cx);
                    });
                });
                cx.run_until_parked();
                let gate = cx.update(|cx| hold_scan_writes(pdf, cx));
                cx.update(|cx| {
                    document.update(cx, |doc, cx| {
                        doc.edit_scan(
                            pages,
                            |options| options.edit_page(pages, |page| page.excluded = true),
                            cx,
                        );
                        doc.detach(false, cx);
                    });
                });
                drop(document);
                cx.run_until_parked();
                fs::write(pdf, crate::whiteboard::build_blank_pdf(next_pages as usize)).unwrap();
                cx.update(|cx| release_scan_writes(gate, cx));
                cx.run_until_parked();
            };

        // 1. Successive detached failures for the same path in one window: dismissing the older
        // notice must leave the newer failure unacknowledged until the newer notice is dismissed.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("repeat.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);

        let window = install_test_window(profile.clone(), cx);
        let expected_title = expected_choices_not_stored_title(cx);

        trigger_detached_failure(&pdf, 3, 4, cx);
        assert_eq!(
            cx.read(|cx| window.read(cx).unwrap().notice_texts()),
            vec![expected_title.clone()]
        );
        assert!(!preserve_now(cx));

        trigger_detached_failure(&pdf, 4, 5, cx);
        assert_eq!(
            cx.read(|cx| window.read(cx).unwrap().notice_texts()),
            vec![expected_title.clone(), expected_title.clone()]
        );
        assert!(!preserve_now(cx));

        // Dismiss the older failure's notice: the newer failure remains unacknowledged.
        let _ = window.update(cx, |workspace, _, cx| workspace.dismiss_notice(0, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| window.read(cx).unwrap().notice_texts()),
            vec![expected_title.clone()]
        );
        assert!(!preserve_now(cx));

        // Dismiss the newer failure's notice: preservation now succeeds.
        let _ = window.update(cx, |workspace, _, cx| workspace.dismiss_notice(0, cx));
        cx.run_until_parked();
        assert!(preserve_now(cx));
        let _ = window.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();

        // 2. Across two windows for the same path: dismissing the old notice in window 1 (or
        // closing window 1) must not clear the newer failure displayed in window 2.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("two-windows.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        write_review_choices(&profile, &pdf);

        let first = install_test_window(profile.clone(), cx);
        trigger_detached_failure(&pdf, 3, 4, cx);
        assert_eq!(
            cx.read(|cx| first.read(cx).unwrap().notice_texts()),
            vec![expected_title.clone()]
        );

        cx.update(|cx| {
            let options = cx.global::<session::Session>().options.clone();
            crate::workspace::window::open(
                options,
                vec![crate::workspace::window::Seed::blank()],
                None,
                cx,
            );
        });
        cx.run_until_parked();
        let second = cx
            .read(session::workspaces)
            .into_iter()
            .find(|handle| handle.window_id() != first.window_id())
            .unwrap();
        let _ = second.update(cx, |_, window, cx| {
            session::set_front(window.window_handle(), cx);
        });
        cx.run_until_parked();

        trigger_detached_failure(&pdf, 4, 5, cx);
        assert_eq!(
            cx.read(|cx| second.read(cx).unwrap().notice_texts()),
            vec![expected_title.clone()]
        );

        // Dismissing window 1's older notice and closing window 1 keeps window 2's newer failure.
        let _ = first.update(cx, |workspace, _, cx| workspace.dismiss_notice(0, cx));
        let _ = first.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
        assert!(!preserve_now(cx));

        let _ = second.update(cx, |workspace, _, cx| workspace.dismiss_notice(0, cx));
        cx.run_until_parked();
        assert!(preserve_now(cx));
        let _ = second.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }
}
