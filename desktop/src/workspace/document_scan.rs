//! The document's scan cleanup review (M21, section 11.2). Detection belongs to the shared document,
//! like its OCR run: it goes on while the workspace is closed or its tab is in the background, every
//! view shows it, and closing the document's last view stops it.
use super::{SharedDocument, session};
use crate::{
    jobs,
    pilot_edit::OcrBasis,
    scan::{
        job::{self, Basis},
        review::Ended,
    },
};
use futures::StreamExt;
use gpui::Context;
use serde_json::json;

enum Event {
    Progress(u32, u32),
    Done(Result<Box<job::Records>, Ended>),
}

impl SharedDocument {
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

    /// One review edit, then detection for the new choices if they need it.
    pub fn edit_scan(
        &mut self,
        pages: u32,
        edit: impl FnOnce(&mut crate::scan::settings::Options),
        cx: &mut Context<Self>,
    ) {
        if self.scan.edit(edit) {
            self.ensure_scan_detection(pages, cx);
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
            cx.notify();
        }
    }
}
