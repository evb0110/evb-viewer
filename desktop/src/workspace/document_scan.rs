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
        review::{Ended, PendingOutput, RunEnd},
    },
};
use futures::StreamExt;
use gpui::Context;
use serde_json::json;

enum Event {
    Progress(u32, u32),
    Done(Result<Box<job::Records>, Ended>),
}

enum Ran {
    Progress(u32, u32),
    Done(Box<Result<(PilotEdit, job::Summary, std::path::PathBuf), RunEnd>>),
}

/// The interface key for why a cleanup failed (`formatScanCleanupErrorByCode`, as far as the engine says).
fn failure(error: &crate::engine::Error) -> &'static str {
    match error.code.as_str() {
        "stale" => "scanCleanup.errors.detectionResultsUnavailable",
        "io" => "scanCleanup.errors.io",
        "exited" | "panic" => "scanCleanup.errors.panic",
        _ => "scanCleanup.errors.nativeFailure",
    }
}

impl SharedDocument {
    /// Starts cleanup of every page, or of `pages`, with the review's records. Its output opens as a new
    /// unsaved document (D28: a store document Save As writes, not a file in a generated-output
    /// folder); this document's bytes are never touched. Returns the error key on refusal.
    pub fn start_scan_run(
        &mut self,
        pages: Option<Vec<u32>>,
        source: gpui::WeakEntity<crate::viewport::Viewer>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if self.scan.run.is_some() {
            return Err("scanCleanup.errors.alreadyRunning");
        }
        let records = self
            .scan
            .current(self.generation)
            .cloned()
            .ok_or("scanCleanup.detectAll.evidenceMissing")?;
        let (basis, lease) = self.scan_basis().ok_or("scanCleanup.noDocument")?;
        let edits = self.edits.clone().ok_or("scanCleanup.noDocument")?;
        let supervisor = jobs::app().map_err(|_| "scanCleanup.errors.toolsUnavailable")?;
        let options = self.scan.options.clone();
        let total = pages
            .as_ref()
            .map_or(records.pages.len() as u32, |p| p.len() as u32);
        let name = output::path(&self.destination(), pages.is_some());
        let running = self.scan.begin_run(total);
        let (serial, stop) = (running.serial, running.stop.clone());
        let owner = self.key;
        session::log(
            json!({"event": "scan-run-started", "pages": total, "partial": pages.is_some()}),
            cx,
        );
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        std::thread::spawn(move || {
            crate::store::drill::delay_at("scan-run");
            let progress = tx.clone();
            let cleaned = job::convert(
                &supervisor,
                owner,
                job::Cleanup {
                    basis: &basis,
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
                Err(Some(error)) => Err(RunEnd::Failed(failure(&error))),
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
        });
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
        Ok(())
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
                "output": summary.output_pages, "spreads": summary.spreads_split}),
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
        }
    }

    /// The bytes a scan job reads now, with the lease that keeps them while it runs.
    pub fn scan_basis(&self) -> Option<(Basis, OcrBasis)> {
        let read = self.edits.as_ref()?.ocr_basis().ok()?;
        Some((
            Basis {
                input: read.input.clone(),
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
        let options = self.scan.options.clone();
        let detecting = self.scan.begin(basis.clone(), pages);
        let (serial, stop) = (detecting.serial, detecting.stop.clone());
        let owner = self.key;
        session::log(json!({"event": "scan-detect-started", "pages": pages}), cx);
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        std::thread::spawn(move || {
            // A drill holds detection here so a lane can stop it before the engine starts.
            crate::store::drill::delay_at("scan-detection");
            let progress = tx.clone();
            let result = job::detect(&supervisor, owner, basis, &options, &stop, &mut |d, t| {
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
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                let ended = matches!(event, Event::Done(_));
                let _ = this.update(cx, |document, cx| {
                    let changed = match event {
                        Event::Progress(done, total) => document.scan.progress(serial, done, total),
                        Event::Done(result) => {
                            let outcome = match &result {
                                Ok(_) => "ready".to_owned(),
                                Err(Ended::Stopped) => "stopped".to_owned(),
                                Err(Ended::Failed(code)) => format!("failed:{code}"),
                            };
                            let settled = document.scan.settle(serial, result.map(|r| *r));
                            session::log(
                                json!({"event": "scan-detect-finished", "outcome": outcome,
                                    "current": settled}),
                                cx,
                            );
                            settled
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

    pub fn stop_scan_detection(&mut self, cx: &mut Context<Self>) {
        if self.scan.detecting.is_some() {
            self.scan.stop();
            session::log(json!({"event": "scan-detect-stop-requested"}), cx);
            cx.notify();
        }
    }

    /// Reads the saved choices for these bytes once (`scan-cleanup-settings.json`), then starts
    /// detection: a workspace opened for the first time does not measure under defaults it is about
    /// to replace. An edit made meanwhile wins over what is read.
    pub fn open_scan(&mut self, pages: u32, cx: &mut Context<Self>) {
        if self.scan.loaded {
            self.ensure_scan_detection(pages, cx);
            return;
        }
        let profile = session::profile(cx);
        let bytes = self.view_path();
        let read = cx.background_executor().spawn(async move {
            let sha256 = preferences::sha256(&bytes).ok();
            let saved = profile.map(|profile| preferences::load(&profile, preferences::now_ms()));
            (sha256, saved)
        });
        cx.spawn(async move |this, cx| {
            let (sha256, saved) = read.await;
            let _ = this.update(cx, |document, cx| {
                if document.scan.loaded {
                    return;
                }
                document.scan.loaded = true;
                if let Some(saved) = saved
                    && !document.scan.can_undo()
                {
                    document.scan.options = saved.options_for(sha256.as_deref());
                }
                session::log(
                    json!({"event": "scan-settings-read", "known": sha256.is_some(),
                        "pages": document.scan.options.page_overrides.len()}),
                    cx,
                );
                document.scan.sha256 = sha256;
                document.ensure_scan_detection(pages, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Writes the choices once edits rest, so a run of steps writes once.
    fn save_scan(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = session::profile(cx) else {
            return;
        };
        self.scan.saves += 1;
        let save = self.scan.saves;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let Ok(Some((options, sha256))) = this.update(cx, |document, _| {
                (document.scan.saves == save)
                    .then(|| (document.scan.options.clone(), document.scan.sha256.clone()))
            }) else {
                return;
            };
            let written = cx
                .background_executor()
                .spawn(async move {
                    preferences::update(
                        &profile,
                        &options,
                        sha256.as_deref(),
                        preferences::now_ms(),
                    )
                })
                .await;
            let _ = this.update(cx, |_, cx| {
                session::log(
                    json!({"event": "scan-settings-written", "ok": written.is_ok()}),
                    cx,
                )
            });
        })
        .detach();
    }

    /// One review edit, then detection for the new choices if they need it.
    pub fn edit_scan(
        &mut self,
        pages: u32,
        edit: impl FnOnce(&mut crate::scan::settings::Options),
        cx: &mut Context<Self>,
    ) {
        if self.scan.edit(edit) {
            self.ensure_scan_detection(pages, cx);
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
