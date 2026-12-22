//! The document's scan cleanup review (M21, section 11.2). Detection belongs to the shared document,
//! like its OCR run: it goes on while the workspace is closed or its tab is in the background, every
//! view shows it, and closing the document's last view stops it.
use super::{SharedDocument, session};
use crate::{
    jobs,
    pilot_edit::{OcrBasis, PilotEdit},
    scan::{
        job::{self, Basis},
        output, preferences,
        review::{Ended, LoadState, PendingOutput, QueuedRun, RunEnd},
        settings::Options,
    },
};
use futures::{StreamExt, channel::oneshot};
use gpui::Context;
use serde_json::json;

const PREFS_DEBOUNCE_MS: u64 = 300;
const PREFS_RETRY_MAX: u32 = 3;
const PREFS_RETRY_BASE_MS: u64 = 500;

enum Event {
    Progress(u32, u32),
    Done(Result<Box<job::Records>, Ended>),
}

enum Ran {
    Progress(u32, u32),
    Done(Box<Result<(PilotEdit, job::Summary, std::path::PathBuf), RunEnd>>),
}

/// The interface key for why a cleanup failed (`formatScanCleanupErrorByCode`, as far as the engine says).
fn failure(error: &crate::engine::Error, options: &Options) -> &'static str {
    match error.code.as_str() {
        "stale" => "scanCleanup.errors.detectionResultsUnavailable",
        "io" => "scanCleanup.errors.io",
        "exited" | "panic" => "scanCleanup.errors.panic",
        _ if options.skip_blank_pages
            && !options.preserve_original_quality
            && error.message == "Scan cleanup produced no output pages" =>
        {
            "scanCleanup.runDisabled.allBlank"
        }
        _ => "scanCleanup.errors.nativeFailure",
    }
}

impl SharedDocument {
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
        if self.scan.run.is_some() || self.scan.has_queued_run() {
            return Err("scanCleanup.errors.alreadyRunning");
        }
        let total_pages = page_boxes.len() as u32;
        let (basis, lease) = self.scan_basis().ok_or("scanCleanup.noDocument")?;
        if let (Some(shown), Some(current)) = (shown_revision, basis.file_revision.as_deref())
            && shown != current
        {
            return Err("scanCleanup.documentChangedBeforeRun");
        }
        let edits = self.edits.clone().ok_or("scanCleanup.noDocument")?;
        let supervisor = jobs::app().map_err(|_| "scanCleanup.errors.toolsUnavailable")?;
        let options = self.scan.options.clone();
        let Some(records) = self.scan.records_for(self.generation, &options).cloned() else {
            drop(lease);
            if self.scan.ended(self.generation).is_some() {
                self.scan.retry();
            }
            self.scan.queue_run(QueuedRun {
                pages: pages.clone(),
                source,
                generation: self.generation,
                options,
                page_boxes,
            });
            self.ensure_scan_detection(total_pages, cx);
            if self.scan.detecting.is_none() {
                self.scan.cancel_queued_run();
                return Err("scanCleanup.detectAll.evidenceMissing");
            }
            session::log(
                json!({"event": "scan-run-queued", "partial": pages.is_some(),
                    "pages": pages.as_ref().map_or(total_pages, |p| p.len() as u32)}),
                cx,
            );
            cx.notify();
            return Ok(());
        };
        self.launch_scan_run(
            pages, page_boxes, source, options, basis, lease, edits, records, supervisor, cx,
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_scan_run(
        &mut self,
        pages: Option<Vec<u32>>,
        page_boxes: std::sync::Arc<[crate::layout::PageBox]>,
        source: gpui::WeakEntity<crate::viewport::Viewer>,
        options: Options,
        basis: Basis,
        lease: OcrBasis,
        edits: PilotEdit,
        records: std::sync::Arc<job::Records>,
        supervisor: jobs::Supervisor,
        cx: &mut Context<Self>,
    ) {
        let output_edits = edits.output_edits(page_boxes);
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
        let total = run_pages.len() as u32;
        let name = output::path(&self.destination(), pages.is_some());
        let running = self.scan.begin_run(run_pages, options.clone());
        let (serial, stop) = (running.serial, running.stop.clone());
        let owner = self.key;
        session::log(
            json!({"event": "scan-run-started", "pages": total, "partial": pages.is_some()}),
            cx,
        );
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        cx.background_executor()
            .spawn(async move {
                crate::store::drill::delay_at("scan-run");
                let progress = tx.clone();
                let cleaned = job::convert(
                    &supervisor,
                    owner,
                    job::Cleanup {
                        basis: &basis,
                        output_edits: Some(&output_edits),
                        options: &options,
                        records: &records,
                        pages: pages.as_deref(),
                    },
                    &stop,
                    &mut |d, t| {
                        let _ = progress.unbounded_send(Ran::Progress(d, t));
                    },
                );
                drop(lease);
                let result = match cleaned {
                    Ok(cleaned) if !stop.stopped() => edits
                        .generated(name.clone(), &cleaned.output.path)
                        .map(|made| (made, cleaned.summary, name))
                        .map_err(|_| RunEnd::Failed("scanCleanup.errors.io")),
                    Ok(_) | Err(None) => Err(RunEnd::Stopped),
                    Err(Some(error)) => Err(RunEnd::Failed(failure(&error, &options))),
                };
                // A stop that came while the output was being kept still wins: nothing opens.
                let result = match result {
                    Ok((made, _, _)) if stop.stopped() => {
                        let _ = made.retire(true);
                        Err(RunEnd::Stopped)
                    }
                    other => other,
                };
                let _ = tx.unbounded_send(Ran::Done(Box::new(result)));
            })
            .detach();
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                let ended = matches!(event, Ran::Done(_));
                let _ = this.update(cx, |document, cx| match event {
                    Ran::Progress(done, total) => {
                        if document.scan.run_progress(serial, done, total) {
                            cx.notify();
                        }
                    }
                    Ran::Done(result) => document.end_scan_run(serial, *result, source.clone(), cx),
                });
                if ended {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn end_scan_run(
        &mut self,
        serial: u64,
        result: Result<(PilotEdit, job::Summary, std::path::PathBuf), RunEnd>,
        source: gpui::WeakEntity<crate::viewport::Viewer>,
        cx: &mut Context<Self>,
    ) {
        let outcome = match &result {
            Ok((_, summary, _)) => json!({"outcome": "opened", "input": summary.input_pages,
                "output": summary.output_pages, "spreads": summary.spreads_split,
                "tagsRemoved": summary.accessibility_tags_removed == Some(true)}),
            Err(RunEnd::Stopped) => json!({"outcome": "stopped"}),
            Err(RunEnd::Failed(code)) => json!({"outcome": "failed", "code": code}),
            Err(RunEnd::Opened(_)) => json!({"outcome": "opened"}),
        };
        let (end, made) = match result {
            Ok((made, summary, name)) => (RunEnd::Opened(summary), Some((made, name))),
            Err(end) => (end, None),
        };
        let summary = match &end {
            RunEnd::Opened(summary) => Some(summary.clone()),
            _ => None,
        };
        if !self.scan.end_run(serial, end) {
            if let Some((made, _)) = made {
                let _ = made.retire(true);
            }
            return;
        }
        let mut line = json!({"event": "scan-run-finished"});
        if let (Some(line), Some(outcome)) = (line.as_object_mut(), outcome.as_object()) {
            line.extend(outcome.clone());
        }
        session::log(line, cx);
        if let Some((made, name)) = made {
            let document = super::recovered(name, made, Default::default(), cx);
            document.update(cx, |document, _| document.scan.made = summary);
            self.scan.output = Some(PendingOutput { source, document });
        }
        cx.notify();
    }

    pub fn stop_scan_run(&mut self, cx: &mut Context<Self>) {
        if self.scan.run.is_some() {
            self.scan.stop_run();
            session::log(json!({"event": "scan-run-stop-requested"}), cx);
            cx.notify();
        } else if self.scan.cancel_queued_run() {
            self.scan.ran = Some(RunEnd::Stopped);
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
            },
            read,
        ))
    }

    /// Starts detection when the review has no records for the bytes the views show and its choices.
    pub fn ensure_scan_detection(&mut self, pages: u32, cx: &mut Context<Self>) {
        if !self.scan.wants_detection(self.generation) {
            return;
        }
        let Some((basis, lease)) = self.scan_basis() else {
            return;
        };
        let Ok(supervisor) = jobs::app() else {
            return;
        };
        let options = self.scan.detection_options(self.generation).clone();
        let detecting = self.scan.begin(basis.clone(), pages);
        let (serial, stop) = (detecting.serial, detecting.stop.clone());
        let owner = self.key;
        session::log(json!({"event": "scan-detect-started", "pages": pages}), cx);
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        cx.background_executor()
            .spawn(async move {
                // A drill holds detection here so a lane can stop it before the engine starts.
                crate::store::drill::delay_at("scan-detection");
                let progress = tx.clone();
                let result =
                    job::detect(&supervisor, owner, basis, &options, &stop, &mut |d, t| {
                        let _ = progress.unbounded_send(Event::Progress(d, t));
                    });
                // The lease keeps the bytes until the engine is done with them.
                drop(lease);
                let result = match result {
                    Ok(records) => Ok(Box::new(records)),
                    Err(_) if stop.stopped() => Err(Ended::Stopped),
                    Err(None) => Err(Ended::Stopped),
                    Err(Some(error)) => Err(Ended::Failed(error.code)),
                };
                let _ = tx.unbounded_send(Event::Done(result));
            })
            .detach();
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                let ended = matches!(event, Event::Done(_));
                let _ = this.update(cx, |document, cx| {
                    let changed = match event {
                        Event::Progress(done, total) => document.scan.progress(serial, done, total),
                        Event::Done(result) => {
                            document.finish_scan_detection(serial, result.map(|r| *r), cx)
                        }
                    };
                    if changed {
                        cx.notify();
                    }
                });
                if ended {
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
        session::log(
            json!({"event": "scan-detect-finished", "outcome": outcome_label,
                "current": settled}),
            cx,
        );
        if settled && let Some(queued) = self.scan.queued_run.take() {
            if queued.generation != self.generation {
                self.scan.ran = Some(RunEnd::Failed("scanCleanup.documentChangedBeforeRun"));
            } else {
                match outcome_kind {
                    DetectionOutcome::Ready => {
                        let launched = (|| -> Result<(), &'static str> {
                            let (basis, lease) =
                                self.scan_basis().ok_or("scanCleanup.noDocument")?;
                            if basis.generation != queued.generation {
                                return Err("scanCleanup.documentChangedBeforeRun");
                            }
                            let edits = self.edits.clone().ok_or("scanCleanup.noDocument")?;
                            let supervisor =
                                jobs::app().map_err(|_| "scanCleanup.errors.toolsUnavailable")?;
                            let records = self
                                .scan
                                .records_for(queued.generation, &queued.options)
                                .cloned()
                                .ok_or("scanCleanup.detectAll.evidenceMissing")?;
                            self.launch_scan_run(
                                queued.pages,
                                queued.page_boxes,
                                queued.source,
                                queued.options,
                                basis,
                                lease,
                                edits,
                                records,
                                supervisor,
                                cx,
                            );
                            Ok(())
                        })();
                        if let Err(key) = launched {
                            self.scan.ran = Some(RunEnd::Failed(key));
                        }
                    }
                    DetectionOutcome::Stopped => {
                        self.scan.ran = Some(RunEnd::Stopped);
                    }
                    DetectionOutcome::Failed => {
                        self.scan.ran = Some(RunEnd::Failed("scanCleanup.detectAll.failed"));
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
            session::log(json!({"event": "scan-detect-stop-requested"}), cx);
            cx.notify();
        }
    }

    /// Reads the saved general preferences once (`scan-cleanup-settings.json`), then starts
    /// detection: a workspace opened for the first time does not measure under defaults it is about
    /// to replace. Edits made while loading are merged into what is read, and no write happens
    /// until the load succeeds (PR-S03).
    pub fn open_scan(&mut self, pages: u32, cx: &mut Context<Self>) {
        match self.scan.load_state {
            LoadState::Loaded => {
                self.ensure_scan_detection(pages, cx);
                return;
            }
            LoadState::Loading => return,
            LoadState::Unloaded | LoadState::Failed => {
                self.scan.load_state = LoadState::Loading;
            }
        }
        let profile = session::profile(cx);
        let read = cx.background_executor().spawn(async move {
            profile
                .map(|profile| preferences::load(&profile, preferences::now_ms()))
                .transpose()
        });
        cx.spawn(async move |this, cx| {
            let saved = read.await;
            let _ = this.update(cx, |document, cx| {
                if document.scan.load_state != LoadState::Loading {
                    return;
                }
                document.finish_scan_load(saved, cx);
                document.ensure_scan_detection(pages, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_scan_load(
        &mut self,
        saved: std::io::Result<Option<preferences::Saved>>,
        cx: &mut Context<Self>,
    ) {
        match saved {
            Ok(saved) => {
                self.scan.load_state = LoadState::Loaded;
                if let Some(saved) = saved {
                    self.scan.apply_loaded(saved.preferences);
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
                self.scan.load_state = LoadState::Failed;
                session::log(
                    json!({"event": "scan-settings-read-failed", "error": error.to_string()}),
                    cx,
                );
            }
        }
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
        let saved = preferences::load(&profile, preferences::now_ms()).map(Some);
        self.finish_scan_load(saved, cx);
    }

    /// Marks the choices dirty and writes them once edits rest, so a run of steps writes once.
    /// Does not write until `open_scan` has loaded cleanly (PR-S03).
    fn save_scan(&mut self, cx: &mut Context<Self>) {
        self.scan.prefs_dirty += 1;
        self.scan.prefs_retries = 0;
        if self.scan.load_state == LoadState::Loaded {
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

    fn write_scan_preferences(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = session::profile(cx) else {
            self.scan.settle_prefs_flushes(true);
            return;
        };
        if self.scan.prefs_writing {
            return;
        }
        if !self.scan.has_pending_prefs() {
            self.scan.settle_prefs_flushes(true);
            return;
        }
        let target = self.scan.prefs_dirty;
        let options = self.scan.options.clone();
        self.scan.prefs_writing = true;
        cx.spawn(async move |this, cx| {
            let written = cx
                .background_executor()
                .spawn(
                    async move { preferences::update(&profile, &options, preferences::now_ms()) },
                )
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
                            document.scan.settle_prefs_flushes(true);
                        }
                    }
                    Err(_) => {
                        // Keep `prefs_dirty > prefs_saved` so the edit is never lost.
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
        // Unreadable saved choices are left alone, and the edit stays unwritten.
        if self.scan.load_state == LoadState::Failed
            && self.scan.prefs_dirty > self.scan.prefs_saved
        {
            let _ = tx.send(false);
            return rx;
        }
        if session::profile(cx).is_none()
            || (!self.scan.has_pending_prefs() && !self.scan.prefs_writing)
        {
            let _ = tx.send(true);
            return rx;
        }
        self.scan.prefs_flushes.push(tx);
        self.write_scan_preferences(cx);
        rx
    }

    /// Synchronous flush when the document's last view detaches so closing within the 300 ms
    /// debounce never drops edits (PR-S03).
    pub fn flush_scan_preferences_sync(&mut self, cx: &mut Context<Self>) {
        self.load_for_flush(cx);
        self.scan.saves += 1;
        if !self.scan.has_pending_prefs() {
            return;
        }
        let Some(profile) = session::profile(cx) else {
            return;
        };
        let target = self.scan.prefs_dirty;
        let written = preferences::update(&profile, &self.scan.options, preferences::now_ms());
        if written.is_ok() {
            self.scan.prefs_saved = self.scan.prefs_saved.max(target);
            self.scan.prefs_retries = 0;
        }
        self.scan.settle_prefs_flushes(written.is_ok());
    }

    /// One review edit, then detection for the new choices if they need it.
    pub fn edit_scan(
        &mut self,
        pages: u32,
        edit: impl FnOnce(&mut crate::scan::settings::Options),
        cx: &mut Context<Self>,
    ) {
        if self.scan.edit(edit) {
            self.open_scan(pages, cx);
            self.save_scan(cx);
            cx.notify();
        }
    }

    pub fn step_scan(&mut self, pages: u32, redo: bool, cx: &mut Context<Self>) {
        let stepped = if redo {
            self.scan.redo()
        } else {
            self.scan.undo()
        };
        if stepped {
            self.ensure_scan_detection(pages, cx);
            self.save_scan(cx);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        scan::settings::{Binarization, LayoutMode},
        workspace::recent::Recent,
    };
    use gpui::{App, AppContext};
    use std::fs;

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
        let other = crate::engine::Error::new("failed", "Other engine failure");
        assert_eq!(
            failure(&other, &options),
            "scanCleanup.errors.nativeFailure"
        );
        assert_eq!(
            failure(&no_output, &Options::default()),
            "scanCleanup.errors.nativeFailure"
        );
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

    #[gpui::test]
    fn edit_during_load_merges_general_preferences_and_never_persists_page_overrides(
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
            cx.new(|cx| SharedDocument::new(pdf.clone(), "rev".into(), None, cx))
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

        // Flush persists only general preferences; reopening the same file never brings back
        // per-document overrides.
        cx.update(|cx| {
            document.update(cx, |doc, cx| doc.flush_scan_preferences_sync(cx));
        });
        let on_disk = preferences::load(&profile, 2_000.0).unwrap().preferences;
        assert_eq!(on_disk.binarization, Binarization::Wolf);
        assert!(!on_disk.crop);
        assert_eq!(on_disk.layout_mode, LayoutMode::Auto);
        assert!(on_disk.page_overrides.is_empty());

        let reopened =
            cx.update(|cx| cx.new(|cx| SharedDocument::new(pdf.clone(), "rev".into(), None, cx)));
        cx.update(|cx| reopened.update(cx, |doc, cx| doc.open_scan(3, cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = reopened.read(cx);
            assert_eq!(doc.scan.options.binarization, Binarization::Wolf);
            assert!(!doc.scan.options.crop);
            assert_eq!(doc.scan.options.layout_mode, LayoutMode::Auto);
            assert!(!doc.scan.options.page(3).excluded);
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
    fn moved_choices_remap_in_memory_and_never_persist(cx: &mut gpui::TestAppContext) {
        use crate::{engine, history::pages::PageMap};

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, crate::whiteboard::build_blank_pdf(3)).unwrap();
        let revision = engine::file_revision(&pdf).unwrap();

        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), None, cx))
        });
        let map = PageMap::move_pages(3, &[0], 3).unwrap();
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
                doc.commit_moved(map.clone(), cx);
                assert!(doc.scan.acknowledged_size_keys.is_empty());
                assert!(doc.scan.options.page(3).excluded);
                assert!(!doc.scan.options.page(1).excluded);
                doc.commit_moved(map.invert(), cx);
                assert!(doc.scan.options.page(1).excluded);
                doc.flush_scan_preferences_sync(cx);
            });
        });
        cx.run_until_parked();
        let on_disk = preferences::load(&profile, preferences::now_ms())
            .unwrap()
            .preferences;
        assert!(on_disk.page_overrides.is_empty());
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

    #[gpui::test]
    fn queued_run_prevents_duplicate_start_and_cancels_cleanly(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let pdf = dir.path().join("scan.pdf");
        fs::write(&pdf, b"%PDF-1.4 synthetic queued bytes").unwrap();

        let document = cx.update(|cx| {
            install_test_session(profile.clone(), cx);
            cx.new(|cx| SharedDocument::new(pdf.clone(), "rev".into(), None, cx))
        });

        let weak = gpui::WeakEntity::new_invalid();
        cx.update(|cx| {
            document.update(cx, |doc, cx| {
                // Queue a run while detection has not finished yet.
                doc.scan.queue_run(QueuedRun {
                    pages: None,
                    source: weak.clone(),
                    generation: doc.generation,
                    options: doc.scan.options.clone(),
                    page_boxes: [].into(),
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
    fn queued_run_freezes_settings_across_edits_while_waiting(cx: &mut gpui::TestAppContext) {
        use crate::{
            layout::PageBox,
            scan::{
                job::{Layout, PageRecord, Records},
                settings::Margins,
            },
        };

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
            let edits = PilotEdit::new(pdf.clone(), None);
            cx.new(|cx| SharedDocument::new(pdf.clone(), revision.clone(), Some(edits), cx))
        });

        let sample_record = |p: u32| PageRecord {
            page: p,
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
        };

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

                // Edit margins, exclusion, and layout while the run waits in the queue.
                doc.edit_scan(
                    2,
                    |o| {
                        o.margins_mm = Margins::all(15.0);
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
                        vec![sample_record(1), sample_record(2)],
                    )
                };
                assert!(doc.finish_scan_detection(detect_serial, Ok(frozen_records()), cx));
                let run = doc.scan.run.as_ref().expect("queued run launched");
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
}
