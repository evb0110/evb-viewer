//! Export from a view. DOCX (A05, `export-docx`, Ctrl+Shift+E): the destination comes from the save
//! dialog, the text from the bytes the view shows with the text review's drafts, and a status line
//! reports pages read with Cancel, then the outcome.
use super::Viewer;
use crate::shell::status::{Message as _, Voice};
use crate::ui::Button;
use crate::{
    engine::Error,
    jobs::{self, Ran, Stop, eta, files},
    ocr::{registry, session::fill},
    output::{
        self,
        docx::{Outcome, Request},
        text_lost_message,
    },
    pilot_edit::combine::{FileLoss, Lost},
    shell::{
        catalog::{Command, Strings},
        commands::Action,
        settings::Settings,
        theme::Theme,
    },
    ui::{self, Dialog, DialogButton, TooltipExt as _, tokens},
    workspace::close::{Job, JobKind},
};
use evb_ui::Look;
use gpui::{
    AnyElement, BoxShadow, ClickEvent, Context, Task, Window, div, point, prelude::*, px, rgba, svg,
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Instant, SystemTime},
};

pub(super) mod annotations;
pub(super) mod attachments;

static EXPORT_OUTCOME_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_export_outcome_seq() -> u64 {
    EXPORT_OUTCOME_SEQ.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone)]
pub struct ExportOutcome {
    seq: u64,
    line: String,
    description: Option<String>,
    detail: Option<String>,
    warn: bool,
    retry: Option<Action>,
    /// Output file to reveal in the file manager for this outcome (W44).
    reveal: Option<PathBuf>,
}

impl ExportOutcome {
    fn warn_about_rights(&mut self, lost: bool, strings: &Strings) {
        if lost {
            self.warn = true;
            self.line.push_str(" · ");
            self.line
                .push_str(strings.text("errors.save.savedLostRights"));
        }
    }

    fn plain(line: String, warn: bool) -> Self {
        Self {
            seq: next_export_outcome_seq(),
            line,
            warn,
            description: None,
            detail: None,
            retry: None,
            reveal: None,
        }
    }
}

const DJVU_BANNER_MAX_WIDTH: f32 = 864.0;
const DJVU_BANNER_NARROW_WIDTH: f32 = 340.0;

#[derive(Default)]
pub(super) struct Export {
    running: Option<(Running, u32, u32)>,
    asked: Option<Instant>,
    estimate: Option<eta::Countdown>,
    /// The outcome line, whether it warns, the dialog Retry reopens, and its reveal path.
    pub(super) outcome: Option<ExportOutcome>,
    /// The outcome of an extraction, whose PDF takes the front in its own tab.
    extracted: Option<u64>,
    /// The outcome of saving attached files, which can be programs: it offers no Open.
    attached: Option<u64>,
    /// Outcome of the most recent completed export run, for agent waiters.
    last_result: Option<Result<serde_json::Value, String>>,
    /// Non-blocking print warning toast (omitted annotations / layout warnings, matching Stable).
    print_warning: Option<(u64, String, String)>,
    /// Per-open-document dismiss state for the floating DjVu banner.
    djvu_banner_dismissed: bool,
    /// Last measured narrow-layout state for the floating DjVu banner (`area` width <= threshold).
    pub(super) _task: Option<Task<()>>,
}

enum Running {
    Docx(Stop),
    /// Copying or saving the listed annotations. The total is zero when no page has to be read.
    Annotations(Stop),
    /// The total is zero for a single file.
    Attachments(Stop),
    /// Only the read-only destination check can be abandoned immediately.
    Choosing(Stop, Option<output::Format>, futures::future::AbortHandle),
    Engine(Stop, output::Format),
    PreparingPrint(Stop, files::Cancel),
    SystemPrint(Option<Stop>),
    /// The printer driver is closing the job and Cancel can no longer stop it.
    FinishingPrint,
}

impl Running {
    fn label(&self) -> &'static str {
        match self {
            Running::Docx(_) => "toolbar.exportDocx",
            Running::Annotations(_) => "sidebar.annotations",
            Running::Attachments(_) => "sidebar.savingAttachments",
            Running::Choosing(_, Some(format), _) | Running::Engine(_, format) => format.status(),
            Running::Choosing(_, None, _) => "pageOps.operationInProgress",
            Running::PreparingPrint(..) => "print.preparing",
            Running::SystemPrint(_) => "print.waitingForSystem",
            Running::FinishingPrint => "pageOps.finishing",
        }
    }

    /// The pages of the present step, and its name when the export has several.
    fn counts(&self, done: u32, total: u32) -> (u32, u32, Option<&'static str>) {
        if !matches!(self, Self::Engine(_, output::Format::MultipageTiff)) {
            return (done, total, None);
        }
        Self::tiff_counts(done, total)
    }

    fn tiff_counts(done: u32, total: u32) -> (u32, u32, Option<&'static str>) {
        let pages = total / 2;
        if done > pages {
            (done - pages, pages, Some("export.combiningTiff"))
        } else {
            (done, pages, Some("export.renderingTiff"))
        }
    }

    /// None once the system has the print.
    fn handle(&self) -> Option<&Stop> {
        match self {
            Self::Docx(stop)
            | Self::Annotations(stop)
            | Self::Attachments(stop)
            | Self::Choosing(stop, ..)
            | Self::Engine(stop, _)
            | Self::PreparingPrint(stop, _) => Some(stop),
            Self::SystemPrint(stop) => stop.as_ref(),
            Self::FinishingPrint => None,
        }
    }

    fn stop(&self) {
        if let Some(stop) = self.handle() {
            stop.stop();
        }
        match self {
            Self::Choosing(_, _, check) => check.abort(),
            Self::PreparingPrint(_, queued) => {
                queued.cancel();
            }
            _ => {}
        }
    }
}

impl Drop for Export {
    fn drop(&mut self) {
        if let Some((running, ..)) = &self.running {
            running.stop();
        }
    }
}

type Count = (u64, u32, u32, Option<eta::Countdown>);

/// Time every page on the worker, even when the window skips a count.
fn progress_for(
    run: u64,
    tiff: bool,
) -> (
    impl Fn(u32, u32) + Clone,
    impl futures::Stream<Item = Ran<Count, ()>> + Unpin,
) {
    let (reporter, reports) = jobs::reports(None);
    let worker = std::sync::Arc::new((std::sync::Mutex::new(eta::Estimate::default()), reporter));
    let tell = move |done, total| {
        let mut estimate = worker.0.lock().unwrap();
        if tiff {
            let (page, pages, _) = Running::tiff_counts(done, total);
            estimate.observe(page, pages);
        } else {
            estimate.observe(done, total);
        }
        worker.1.progress((run, done, total, estimate.countdown()));
    };
    (tell, reports)
}

async fn report_progress(
    viewer: gpui::WeakEntity<Viewer>,
    mut cx: impl gpui::AppContext,
    mut reports: impl futures::Stream<Item = Ran<Count, ()>> + Unpin,
) {
    use futures::StreamExt;
    let _ = viewer.update(&mut cx, |viewer, _| viewer.export.estimate = None);
    while let Some(Ran::Progress((run, done, total, estimate))) = reports.next().await {
        let _ = viewer.update(&mut cx, |viewer, cx| {
            if let Some((running, d, t)) = &mut viewer.export.running
                && running.handle().is_some_and(|stop| stop.run() == run)
            {
                (*d, *t) = (done, total);
                viewer.export.estimate = estimate;
                cx.notify();
            }
        });
    }
}

impl Viewer {
    pub(super) fn exporting(&self) -> bool {
        self.export.running.is_some()
    }

    pub(super) fn finishing_print(&self) -> bool {
        matches!(self.export.running, Some((Running::FinishingPrint, ..)))
    }

    pub(super) fn export_label(&self) -> Option<&'static str> {
        Some(self.export.running.as_ref()?.0.label())
    }

    /// The export or print that a close can ask to stop. A print the system has taken over
    /// does not hold the close; a finishing print holds it through `close_blocked` without
    /// offering Stop.
    pub(super) fn export_job(&self) -> Option<(Job, Option<(u32, u32)>)> {
        let (running, done, total) = self.export.running.as_ref()?;
        let stop = running.handle()?;
        let kind = match running {
            Running::PreparingPrint(..) | Running::SystemPrint(_) => JobKind::Print,
            _ => JobKind::Export,
        };
        // The counts of a print or of one step among several are not pages of the result.
        let pages = (kind == JobKind::Export && *total > 0)
            .then(|| running.counts(*done, *total))
            .and_then(|(done, total, step)| step.is_none().then_some((done, total)));
        (!stop.stopped()).then(|| {
            let job = Job {
                document: 0,
                kind,
                run: stop.run(),
            };
            (job, pages)
        })
    }

    #[cfg(test)]
    pub(crate) fn set_exporting_for_test(&mut self, running: bool) {
        self.export.running = running.then_some((Running::SystemPrint(None), 0, 1));
    }

    #[cfg(test)]
    pub(crate) fn set_finishing_print_for_test(&mut self, finishing: bool) {
        self.export.running = finishing.then_some((Running::FinishingPrint, 0, 1));
    }

    #[cfg(test)]
    pub(super) fn start_docx_for_test(&mut self) -> Stop {
        let stop = Stop::default();
        self.export.running = Some((Running::Docx(stop.clone()), 1, 5));
        stop
    }

    pub(super) fn exporting_docx(&self) -> bool {
        matches!(self.export.running, Some((Running::Docx(_), ..)))
    }

    pub(super) fn clear_export_result(&mut self) {
        self.export.last_result = None;
    }

    pub(super) fn export_result(&self) -> Option<Result<serde_json::Value, String>> {
        self.export.last_result.clone()
    }

    #[cfg(test)]
    pub(super) fn set_export_result_for_test(
        &mut self,
        result: Option<Result<serde_json::Value, String>>,
    ) {
        self.export.last_result = result;
    }

    /// Surfaces a completed Extract-to-New-PDF file through the standard saved-file
    /// success toast (Success tone + Show in folder) rather than the editor error toast.
    pub(super) fn extracted_pages_saved(
        &mut self,
        file: &output::pdf_copy::Written,
        cx: &mut Context<Self>,
    ) {
        let name = file
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let strings = &cx.global::<Settings>().active.strings;
        let title = strings.text("pageOps.extractPages").to_owned();
        let line = if name.is_empty() {
            title
        } else {
            format!("{title} · {name}")
        };
        self.editor.feedback_key("");
        let mut notice = ExportOutcome::plain(line, false);
        notice.description = file
            .signature_warning
            .then(|| strings.text("pageOps.rewrittenSignatures").to_owned());
        notice.reveal = Some(file.path.clone());
        notice.warn_about_rights(file.lost_rights, strings);
        self.export.extracted = Some(notice.seq);
        self.export.outcome = Some(notice);
        self.record(serde_json::json!({"event": "pages-extracted"}));
    }

    /// Whether the export notice names an extracted PDF. It stays when that PDF's tab is in front.
    pub(crate) fn extraction_notice(&self) -> bool {
        let shown = self.export.outcome.as_ref().map(|outcome| outcome.seq);
        shown.is_some() && shown == self.export.extracted
    }

    #[cfg(test)]
    pub(crate) fn pages_extracted_for_test(
        &mut self,
        written: output::pdf_copy::Written,
        cx: &mut Context<Self>,
    ) {
        self.finish_extract_pages(Ok(written), cx);
        cx.notify();
    }

    /// The Assistant's Extract with `task` for its worker. Answers what the Assistant waits for.
    #[cfg(test)]
    pub(crate) fn agent_extraction_for_test(
        &mut self,
        task: gpui::Task<Result<output::pdf_copy::Written, crate::engine::Error>>,
        cx: &mut Context<Self>,
    ) -> super::agent::Wait {
        let pages = serde_json::json!({"selectedPages": [1]});
        let (receipt, wait, _) =
            super::agent::PageReceipt::new(pages, std::time::Duration::from_secs(60));
        self.follow_extraction(task, Some(receipt), cx);
        wait
    }

    /// Only the read-only approval may be abandoned while its drive still holds the call.
    pub(super) fn choose_destination<T, F>(
        &mut self,
        folder: &Path,
        name: &str,
        format: Option<output::Format>,
        count: u32,
        check: F,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<T>, String>>
    where
        T: Send + 'static,
        F: FnOnce(PathBuf, SystemTime, &Strings) -> T + Send + 'static,
    {
        use crate::store::reach;
        self.controls.set_picker(true);
        let strings = cx.global::<Settings>().active.strings.clone();
        let response = cx.prompt_for_new_path(folder, Some(name));
        cx.spawn(async move |viewer, cx| {
            let answer = response.await;
            let closed = SystemTime::now();
            let picked = viewer.update(cx, |viewer, cx| {
                viewer.controls.set_picker(false);
                cx.notify();
                let path = match answer {
                    Ok(Ok(Some(path))) => path,
                    Ok(Ok(None)) => return Ok(None),
                    _ => return Err(strings.text("errors.export.writeFailed").to_owned()),
                };
                let (abort, registration) = futures::future::AbortHandle::new_pair();
                let check = Running::Choosing(Stop::default(), format, abort);
                viewer.export.running = Some((check, 0, count));
                viewer.export.estimate = None;
                viewer.export.outcome = None;
                viewer.export.last_result = None;
                Ok(Some((path, registration)))
            });
            let Some((path, registration)) = picked.unwrap_or(Ok(None))? else {
                return Ok(None);
            };
            let words = strings.clone();
            let drive = path.clone();
            let work = files::run(path.clone(), cx.background_executor(), move || {
                reach::while_it_delivers(&drive, reach::patience_for(&drive), move || {
                    check(path, closed, &words)
                })
                .ok_or(drive)
            });
            match futures::future::Abortable::new(work, registration).await {
                Ok(Ok(answer)) => Ok(Some(answer)),
                Err(_) => Ok(None),
                Ok(Err(path)) => {
                    let file = path.file_name().unwrap_or_default().to_string_lossy();
                    Err(strings
                        .text("errors.workspace.driveSilentFileDescription")
                        .replace("{fileName}", &format!("\u{2068}{file}\u{2069}")))
                }
            }
        })
    }

    pub(super) fn finish_choice<T>(
        &mut self,
        owner: u64,
        choice: Result<Option<T>, String>,
        cx: &mut Context<Self>,
    ) -> Option<(Stop, T)> {
        cx.notify();
        let stop = match self.export.running.take() {
            Some((Running::Choosing(stop, ..), ..)) if !stop.stopped() => Some(stop),
            None => None,
            _ => return None,
        };
        if self.shared().is_none_or(|doc| doc.read(cx).key != owner) {
            return None;
        }
        match choice {
            Ok(answer) => stop.zip(answer),
            Err(line) => {
                self.export.last_result = Some(Err(line.clone()));
                self.export.outcome = Some(ExportOutcome::plain(line, true));
                None
            }
        }
    }

    /// Asks where, then writes the DOCX of the selected 1-based physical `pages`
    /// chosen on the bytes of `generation` (§7 DOCX page scope).
    pub(super) fn export_docx_pages(
        &mut self,
        pages: Vec<u32>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.exporting() || !self.targets_current(generation, cx) {
            return;
        }
        let Some(source) = self.text_source(cx) else {
            self.open_error("errors.ocr.exportDocx", None, cx);
            return;
        };
        let Some(shared) = self.shared() else {
            return;
        };
        let document = shared.read(cx);
        let reviewed = document.review.snapshot();
        let fallback_rtl = document
            .ocr
            .settings
            .languages
            .iter()
            .any(|code| registry::language(code).is_some_and(|l| l.rtl));
        let owner = source.owner;
        let selected_count = pages.len() as u32;
        let directory = crate::output::folder(&source.destination);
        let name = docx_name(&source.destination);
        let request = Request {
            source,
            pages: Some(pages),
            reviewed,
            fallback_rtl,
        };
        let strings = cx.global::<Settings>().active.strings.clone();
        let choice = self.choose_destination(
            &directory,
            &name,
            None,
            selected_count,
            move |path, closed, words| {
                let chosen = request
                    .choose(&path, words)
                    .and_then(|chosen| output::in_time(&path, closed, words).map(|()| chosen));
                (request, path, chosen)
            },
            cx,
        );
        self.export._task = Some(cx.spawn(async move |viewer, cx| {
            let choice = choice.await;
            let Ok(Some((stop, (request, path, chosen)))) = viewer.update(cx, |viewer, cx| {
                let approved = viewer.finish_choice(owner, choice, cx)?;
                if !viewer.targets_current(generation, cx) {
                    return None;
                }
                viewer.export.running =
                    Some((Running::Docx(approved.0.clone()), 0, selected_count));
                viewer.export.asked = Some(Instant::now());
                viewer
                    .record(serde_json::json!({"event": "docx-started", "pages": selected_count}));
                Some(approved)
            }) else {
                return;
            };
            #[cfg(test)]
            crate::store::drill::point("export:chosen").unwrap();
            let (tell, rx) = progress_for(stop.run(), false);
            let queue = stop.clone();
            let work = files::run(path, cx.background_executor(), move || {
                request.run(chosen?, &stop, &strings, &tell)
            });
            let progress = report_progress(viewer.clone(), cx.clone(), rx);
            let (result, ()) = futures::join!(queue.file(work), progress);
            let result = result.unwrap_or(Ok(Outcome::Cancelled));
            let _ = viewer.update(cx, |viewer, cx| {
                let asked = viewer.export.asked.take();
                let stopped = viewer
                    .export
                    .running
                    .take()
                    .and_then(|(running, ..)| running.handle().map(Stop::stopped))
                    .unwrap_or(false);
                if viewer.shared().is_none_or(|doc| doc.read(cx).key != owner) {
                    cx.notify();
                    return;
                }
                let strings = &cx.global::<Settings>().active.strings;
                let (reveal, lost) = match &result {
                    Ok(Outcome::Saved {
                        path, lost_rights, ..
                    }) => (Some(path.clone()), *lost_rights),
                    _ => (None, false),
                };
                let name = reveal
                    .as_deref()
                    .and_then(Path::file_name)
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                viewer.export.last_result = Some(match &result {
                    Ok(Outcome::Saved { unavailable, .. }) if !unavailable.is_empty() => {
                        Ok(serde_json::json!({
                            "partial": true,
                            "name": name,
                            "unavailablePages": &unavailable[..unavailable.len().min(5)],
                            "more": unavailable.len() > 5,
                        }))
                    }
                    Ok(Outcome::Saved { .. }) => Ok(serde_json::json!({})),
                    Ok(Outcome::NoText) => Err(strings.text("errors.ocr.noText").to_owned()),
                    Ok(Outcome::Cancelled) => Err("DOCX export was cancelled.".into()),
                    Err(message) => Err(message.line.clone()),
                });
                let mut description = None;
                let mut detail = None;
                let (event, outcome) = match result {
                    Ok(Outcome::Saved { unavailable, .. }) if unavailable.is_empty() => {
                        description = Some(fill(
                            strings.text("notifications.docxSavedDescription"),
                            &[("name", name)],
                        ));
                        (
                            "saved",
                            Some((
                                strings.text("notifications.docxSavedTitle").to_owned(),
                                false,
                                None,
                            )),
                        )
                    }
                    Ok(Outcome::Saved { unavailable, .. }) => {
                        let listed =
                            crate::page_range::listed_of(&unavailable, unavailable.len(), strings);
                        (
                            "partial",
                            Some((
                                format!(
                                    "{} · {}",
                                    strings.text("notifications.docxSavedTitle"),
                                    fill(
                                        strings.text("notifications.docxPartialDescription"),
                                        &[("name", name), ("pages", listed)]
                                    )
                                ),
                                true,
                                None,
                            )),
                        )
                    }
                    Ok(Outcome::NoText) => (
                        "no-text",
                        Some((strings.text("errors.ocr.noText").to_owned(), true, None)),
                    ),
                    Ok(Outcome::Cancelled) => ("cancelled", None),
                    Err(message) => {
                        crate::app_log::error(&format!(
                            "DOCX export failed: {}",
                            message.diagnostic_text()
                        ));
                        detail = message.detail;
                        (
                            "failed",
                            Some((
                                message.line,
                                true,
                                Some(Action::Reader(Command::ExportDocx)),
                            )),
                        )
                    }
                };
                viewer.record(serde_json::json!({"event": "docx-finished", "outcome": event}));
                viewer.export.outcome = outcome.map(|(line, warn, retry)| ExportOutcome {
                    seq: next_export_outcome_seq(),
                    description,
                    detail,
                    line,
                    warn,
                    retry,
                    reveal,
                });
                if let Some(notice) = &mut viewer.export.outcome {
                    notice.warn_about_rights(lost, strings);
                }
                if !stopped
                    && !matches!(event, "cancelled")
                    && let Some(asked) = asked
                {
                    crate::workspace::attention::job_ended(asked, cx);
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn cancel_export(&mut self, cx: &mut Context<Self>) {
        if let Some((cancel, ..)) = &self.export.running {
            cancel.stop();
            let event = match cancel {
                Running::Docx(_) => "docx-cancel-requested",
                Running::Annotations(_) => "annotations-cancel-requested",
                Running::Attachments(_) => "attachments-cancel-requested",
                Running::Choosing(..) | Running::Engine(..) => "output-cancel-requested",
                Running::PreparingPrint(..) | Running::SystemPrint(Some(_)) => {
                    "print-cancel-requested"
                }
                Running::SystemPrint(None) | Running::FinishingPrint => return,
            };
            self.record(serde_json::json!({"event": event}));
            cx.notify();
        }
    }

    /// The export's status toast: pages read with Cancel, then its outcome.
    #[cfg(test)]
    pub(crate) fn set_export_outcome_for_test(
        &mut self,
        line: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.export.outcome = Some(ExportOutcome::plain(line.into(), false));
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_export_failure_for_test(
        &mut self,
        line: impl Into<String>,
        retry: Action,
        cx: &mut Context<Self>,
    ) {
        self.export.outcome = Some(ExportOutcome {
            seq: next_export_outcome_seq(),
            description: Some("Write failed".into()),
            detail: Some("io error".into()),
            line: line.into(),
            warn: true,
            retry: Some(retry),
            reveal: None,
        });
        cx.notify();
    }

    pub(super) fn export_toast(
        &self,
        tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
        cx: &gpui::App,
    ) -> Option<crate::ui::ToastItem> {
        use crate::ui::{ToastAction, ToastItem, ToastLifetime, ToastTone};
        let strings = &cx.global::<Settings>().active.strings;
        let weak = viewer.downgrade();
        // A conversion shows its progress in its own dialog, not here.
        if self.converting() {
            return None;
        }
        if let Some((active, done, total)) = &self.export.running {
            let (done, total, phase) = active.counts(*done, *total);
            let label = strings.text(phase.unwrap_or_else(|| active.label()));
            let finishing = matches!(active, Running::FinishingPrint);
            let stopping = active.handle().is_some_and(Stop::stopped);
            let left = self.export.estimate.as_ref().and_then(eta::Countdown::left);
            let line = if stopping {
                strings.text("pageOps.canceling").to_owned()
            } else if matches!(active, Running::SystemPrint(_) | Running::FinishingPrint)
                || total == 0
            {
                label.to_owned()
            } else {
                eta::with_time(format!("{label} · {done}/{total}"), left, strings)
            };
            let mut item = ToastItem::new(format!("export-{tab_id}"), ToastTone::Info, line)
                .lifetime(ToastLifetime::Persistent)
                .dismissible(false);
            item.countdown = !stopping
                && total > 0
                && !matches!(active, Running::SystemPrint(_) | Running::FinishingPrint)
                && left.is_some();
            if !stopping && !matches!(active, Running::SystemPrint(None)) {
                let cancel_label = strings
                    .text(if matches!(active, Running::Docx(_)) {
                        "toolbar.cancelDocxExport"
                    } else {
                        "common.cancel"
                    })
                    .to_owned();
                let cancel_viewer = weak;
                item = item.action(
                    ToastAction::new("docx-status-action", cancel_label, move |_, cx| {
                        let _ = cancel_viewer.update(cx, |viewer, cx| viewer.cancel_export(cx));
                    })
                    .stops()
                    .enabled(!finishing),
                );
            }
            return Some(item);
        }

        let ExportOutcome {
            seq,
            description,
            detail,
            line,
            warn,
            retry,
            reveal,
        } = self.export.outcome.as_ref()?;
        let seq = *seq;
        let mut item = if *warn && reveal.is_none() {
            ToastItem::error(
                format!("export-{tab_id}"),
                line.clone(),
                description.clone(),
                detail.clone(),
            )
            .lifetime(ToastLifetime::Failure)
        } else {
            let mut item = ToastItem::new(
                format!("export-{tab_id}"),
                if *warn {
                    ToastTone::Warning
                } else {
                    ToastTone::Success
                },
                line.clone(),
            )
            .lifetime(if reveal.is_some() {
                ToastLifetime::SavedFile
            } else {
                ToastLifetime::Default
            });
            if let Some(description) = description {
                item = item.description(description.clone());
            }
            item
        };
        if description.is_some() {
            item.show_status_icon = false;
        }
        if let Some(retry) = *retry {
            let retry_label = strings.text("common.retry").to_owned();
            let retry_viewer = weak.clone();
            item = item.action(
                ToastAction::new("export-retry", retry_label, move |window, cx| {
                    let _ = retry_viewer.update(cx, |viewer, cx| {
                        viewer.export.outcome = None;
                        viewer.open_output(retry, window, cx);
                    });
                })
                .primary(),
            );
        }
        if let Some(path) = reveal.clone() {
            // Offer to open the saved file alongside the source, unless it is already open here.
            if !self.extraction_notice()
                && self.export.attached != Some(seq)
                && !self.document.as_ref().is_some_and(|doc| doc.path == path)
            {
                let open_path = path.clone();
                item = item.action(
                    ToastAction::new(
                        "export-open",
                        strings.text("textReview.open").to_owned(),
                        move |_, cx| {
                            let _ = crate::shell::reveal::open_saved_file(&open_path, cx);
                        },
                    )
                    .icon("ph:arrow-square-out"),
                );
            }
            let reveal_label = strings.text("status.showInFolder").to_owned();
            item = item.action(
                ToastAction::new("export-reveal-in-folder", reveal_label, move |_, cx| {
                    let _ = crate::shell::reveal::reveal_in_folder(&path, cx);
                })
                .icon("ph:folder-open"),
            );
        }
        let dismiss_viewer = weak.clone();
        let expire_viewer = weak;
        item = item
            .revision(seq)
            .on_dismiss(move |_, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| {
                    if viewer.export.outcome.as_ref().is_some_and(|o| o.seq == seq) {
                        viewer.export.outcome = None;
                        cx.notify();
                    }
                });
            })
            .on_expire(move |cx| {
                let _ = expire_viewer.update(cx, |viewer, cx| {
                    if viewer.export.outcome.as_ref().is_some_and(|o| o.seq == seq) {
                        viewer.export.outcome = None;
                        cx.notify();
                    }
                });
            });
        Some(item)
    }

    pub(super) fn print_warning_toast(
        &self,
        tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
    ) -> Option<crate::ui::ToastItem> {
        use crate::ui::{ToastItem, ToastLifetime, ToastTone};
        let (seq, title, description) = self.export.print_warning.as_ref()?;
        let seq = *seq;
        let dismiss_viewer = viewer.downgrade();
        let expire_viewer = viewer.downgrade();
        Some(
            ToastItem::new(
                format!("print-warning-{tab_id}"),
                ToastTone::Warning,
                title.clone(),
            )
            .description(description.clone())
            .lifetime(ToastLifetime::Default)
            .revision(seq)
            .on_dismiss(move |_, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| {
                    if viewer
                        .export
                        .print_warning
                        .as_ref()
                        .is_some_and(|(s, _, _)| *s == seq)
                    {
                        viewer.export.print_warning = None;
                        cx.notify();
                    }
                });
            })
            .on_expire(move |cx| {
                let _ = expire_viewer.update(cx, |viewer, cx| {
                    if viewer
                        .export
                        .print_warning
                        .as_ref()
                        .is_some_and(|(s, _, _)| *s == seq)
                    {
                        viewer.export.print_warning = None;
                        cx.notify();
                    }
                });
            }),
        )
    }
}

fn loss_message(loss: &Lost, strings: &Strings) -> String {
    match loss {
        Lost::Text(pages) => text_lost_message(pages, strings),
        Lost::Attachments => strings.text("pageOps.attachmentsDamaged").to_owned(),
        Lost::Calculation => strings.text("pageOps.calculationDisabled").to_owned(),
        Lost::Formatting => strings.text("pageOps.formattingDisabled").to_owned(),
        Lost::Validation => strings.text("pageOps.validationDisabled").to_owned(),
        Lost::Submit => strings.text("pageOps.submitDisabled").to_owned(),
        Lost::Reset => strings.text("pageOps.resetDisabled").to_owned(),
        Lost::Button => strings.text("pageOps.buttonDisabled").to_owned(),
        Lost::Signature => strings.text("pageOps.signatureRemoved").to_owned(),
        Lost::Xfa => strings.text("pageOps.xfaRemoved").to_owned(),
        Lost::Script => strings.text("pageOps.scriptDisabled").to_owned(),
        Lost::Visibility => strings.text("pageOps.visibilityDisabled").to_owned(),
        Lost::Keystroke => strings.text("pageOps.keystrokeDisabled").to_owned(),
        Lost::Field => strings.text("pageOps.fieldDetached").to_owned(),
        Lost::Tags => strings.text("pageOps.tagsRemoved").to_owned(),
        Lost::Import => strings.text("pageOps.importDisabled").to_owned(),
    }
}

/// The same for documents made of several files: one line for each file that lost something.
pub(crate) fn losses_in_files(losses: &[FileLoss], strings: &Strings) -> String {
    let mut lines = Vec::new();
    for group in losses.chunk_by(|a, b| a.file == b.file && a.lost != b.lost) {
        let file = &group[0].file;
        let text = group
            .iter()
            .map(|loss| loss_message(&loss.lost, strings))
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(if file.is_empty() {
            text
        } else {
            format!("{file}: {text}")
        });
    }
    lines.join("\n")
}

/// Formats the omitted-annotation / layout warning copy shared between the
/// non-blocking warning toast and the CUPS queue chooser.
pub(super) fn print_warning_copy(prepared: &output::Prepared, cx: &gpui::App) -> (String, String) {
    let strings = &cx.global::<Settings>().active.strings;
    let count = if prepared.omitted > 0 {
        prepared.omitted as usize
    } else {
        prepared.warnings.len()
    };
    let title = strings.text("print.omittedAnnotationsTitle").to_owned();
    let mut description = strings.count("print.omittedAnnotationsDescription", count);
    if !prepared.warnings.is_empty() {
        let pages: Vec<u32> = prepared.warnings.iter().map(|w| w.page).collect();
        let list = crate::page_range::listed(&pages, usize::MAX, strings).0;
        let page_label = strings
            .text("print.fileNamePages")
            .replace("{pages}", &list);
        description.push_str(" (");
        description.push_str(&page_label);
        description.push(')');
    }
    (title, description)
}

impl Viewer {
    /// Only this tab is modal. A second tab can still be created, and the result
    /// is attached to this view without focusing it in the background.
    pub(super) fn converting(&self) -> bool {
        self.pdf_progress().is_some()
    }

    fn pdf_progress(&self) -> Option<(u32, u32)> {
        match &self.export.running {
            Some((
                Running::Choosing(_, Some(output::Format::Pdf), _)
                | Running::Engine(_, output::Format::Pdf),
                done,
                total,
            )) => Some((*done, *total)),
            _ => None,
        }
    }

    fn djvu_banner_visible(&self) -> bool {
        let is_djvu = self
            .document
            .as_ref()
            .is_some_and(|doc| matches!(doc.source, super::Source::Djvu(_)));
        is_djvu
            && !self.converting()
            && !self.export.djvu_banner_dismissed
            && !self.is_settings_page()
            && !self.is_combine_page()
    }

    pub(super) fn dismiss_djvu_banner(&mut self, cx: &mut Context<Self>) {
        if !self.export.djvu_banner_dismissed {
            self.export.djvu_banner_dismissed = true;
            cx.notify();
        }
    }

    pub(super) fn reset_djvu_banner(&mut self) {
        self.export.djvu_banner_dismissed = false;
    }

    /// Floating view-only pill banner anchored near top-center of the DjVu document viewport
    /// matching Stable's `DjvuBanner.vue` (B5 / Track K).
    pub(super) fn djvu_banner(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.djvu_banner_visible() {
            return None;
        }
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = Look::of(cx).scale(window);
        let palette = crate::ui::contrast::palette(active.dark);
        #[expect(clippy::disallowed_methods, reason = "to move: colour")]
        let shadows: Vec<BoxShadow> = palette
            .shadow_popup
            .iter()
            .map(|s| BoxShadow {
                color: rgba(s.color).into(),
                offset: point(px(s.x), px(s.y)),
                blur_radius: px(s.blur),
                spread_radius: px(s.spread),
                inset: false,
            })
            .collect();
        let page_width = self.page_width(window, cx);
        let narrow = page_width > 0.0 && page_width <= DJVU_BANNER_NARROW_WIDTH * scale;

        let hint = active.strings.text("djvu.bannerHint").to_owned();
        let action_label = active.strings.text("menu.convertToPdf").to_owned();
        let close_label = active.strings.text("common.close").to_owned();
        let convert_entity = cx.entity();
        let dismiss_entity = cx.entity();

        let info_icon = svg()
            .path("ph:info")
            .size(px(tokens::ICON_SIZE_MD * scale))
            .flex_none()
            .text_color(theme.primary);

        let convert_btn = div()
            .flex_none()
            .on_children_prepainted(move |bounds, _, cx| {
                if let Some(btn_bounds) = bounds.first().copied() {
                    convert_entity.update(cx, |viewer, _| {
                        viewer
                            .sidebar_bounds
                            .insert("djvu-banner-convert", btn_bounds);
                    });
                }
            })
            .child(
                Button::outline("djvu-banner-convert", action_label, theme, scale)
                    .small()
                    .truncated()
                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.open_output(crate::shell::commands::Action::ConvertDjvu, window, cx);
                    })),
            );

        let dismiss_btn = div()
            .flex_none()
            .debug_selector(|| "djvu-banner-dismiss".into())
            .on_children_prepainted(move |bounds, _, cx| {
                if let Some(btn_bounds) = bounds.first().copied() {
                    dismiss_entity.update(cx, |viewer, _| {
                        viewer
                            .sidebar_bounds
                            .insert("djvu-banner-dismiss", btn_bounds);
                    });
                }
            })
            .child(
                ui::IconButton::new("djvu-banner-dismiss", "ph:x", close_label)
                    .size(px(tokens::CONTROL_HEIGHT_XS * scale))
                    .icon_size(px(tokens::CONTROL_ICON_SM * scale))
                    .radius(px(tokens::CONTROL_RADIUS))
                    .icon_color(theme.muted)
                    .states(theme.raised)
                    .hover_fg(theme.text)
                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                        viewer.dismiss_djvu_banner(cx);
                    })),
            );

        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .when(narrow, |d| d.flex_wrap())
            .gap(px(tokens::SPACE_SM * scale))
            .child(convert_btn)
            .child(dismiss_btn);

        let pill = if narrow {
            div()
                .id("djvu-banner")
                .debug_selector(|| "djvu-banner".into())
                .occlude()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_SM * scale))
                .py(px(tokens::SPACE_SM * scale))
                .px(px(tokens::SPACE_LG * scale))
                .bg(theme.elevated.opacity(0.94))
                .border_1()
                .border_color(theme.border)
                .rounded(px(tokens::RADIUS_XL))
                .shadow(shadows)
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(tokens::SPACE_XL * scale))
                        .child(div().pt(px(tokens::SPACE_2XS * scale)).child(info_icon))
                        .child(
                            div()
                                .id("djvu-banner-text")
                                .debug_selector(|| "djvu-banner-text".into())
                                .message(Voice::Status, hint.clone())
                                .flex_1()
                                .min_w_0()
                                .py(px(tokens::SPACE_2XS * scale))
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(hint),
                        ),
                )
                .child(
                    div()
                        .pl(px((tokens::ICON_SIZE_MD + tokens::SPACE_XL) * scale))
                        .child(actions),
                )
        } else {
            div()
                .id("djvu-banner")
                .debug_selector(|| "djvu-banner".into())
                .occlude()
                .max_w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(tokens::SPACE_XL * scale))
                .py(px(tokens::SPACE_SM * scale))
                .px(px(tokens::SPACE_LG * scale))
                .bg(theme.elevated.opacity(0.94))
                .border_1()
                .border_color(theme.border)
                .rounded_full()
                .shadow(shadows)
                .child(info_icon)
                .child(
                    div()
                        .id("djvu-banner-text")
                        .debug_selector(|| "djvu-banner-text".into())
                        .message(Voice::Status, hint.clone())
                        .min_w_0()
                        .flex_shrink(1.0)
                        .truncate()
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .line_height(gpui::relative(tokens::LINE_HEIGHT_XS))
                        .text_color(theme.muted)
                        .app_tooltip(hint.clone(), "")
                        .child(hint),
                )
                .child(actions)
        };

        Some(
            div()
                .absolute()
                .top(px(tokens::SPACE_LG * scale))
                .left(px((tokens::SPACE_12XL + tokens::SCROLLBAR_SIZE) * scale))
                .right(px((tokens::SPACE_12XL + tokens::SCROLLBAR_SIZE) * scale))
                .flex()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(DJVU_BANNER_MAX_WIDTH * scale))
                        .flex()
                        .justify_center()
                        .child(pill),
                )
                .into_any_element(),
        )
    }

    /// One modal for the entire PDF export. Escape, Enter and Space cancel.
    pub(super) fn conversion_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (done, total) = self.pdf_progress()?;
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let title = if self
            .document
            .as_ref()
            .is_some_and(|doc| matches!(doc.source, super::Source::Djvu(_)))
        {
            active.strings.text("djvu.overlayConverting")
        } else {
            active
                .strings
                .text("print.exportPdf")
                .trim_end_matches(['…', '.'])
        }
        .to_owned();
        let cancel = active.strings.text("common.cancel").to_owned();
        let left = self.export.estimate.as_ref().and_then(eta::Countdown::left);
        let count = eta::with_time(format!("{done}/{total}"), left, &active.strings);
        let label = title.clone();
        let fill = ((done as f32) / (total.max(1) as f32)).clamp(0.0, 1.0);
        let viewer = cx.entity().downgrade();
        Some(
            Dialog::new(&self.focus, title)
                .width(440.)
                .keyboard(false)
                .button(DialogButton::secondary(cancel, move |_, cx| {
                    let _ = viewer.update(cx, |viewer, cx| viewer.cancel_export(cx));
                }))
                .child(ui::ProgressBar::new("conversion-progress", label).value(Some(fill)))
                .child(
                    div()
                        .text_color(theme.muted)
                        .children(left.map(|_| crate::ui::motion::Countdown))
                        .child(count),
                )
                .into_any_element(),
        )
    }

    /// The converted PDF takes the DjVu's place in this view, on the same
    /// page and at the same zoom. `pages` are the source pages it holds.
    pub(super) fn open_converted(
        &mut self,
        pdf: super::Opened,
        pages: &[u32],
        cx: &mut Context<Self>,
    ) {
        let mut anchor = self.live_anchor();
        anchor.page = pages.partition_point(|&page| (page as usize) < anchor.page) + 1;
        anchor.page = anchor.page.min(pages.len().max(1));
        let (zoom, rotation) = (self.zoom, self.rotation);
        let (continuous, view_mode) = (self.continuous, self.view_mode);
        self.release(cx);
        self.accept(pdf, cx);
        (self.zoom, self.rotation) = (zoom, rotation);
        (self.continuous, self.view_mode) = (continuous, view_mode);
        self.page = anchor.page;
        self.tab.anchor = Some(anchor);
    }

    /// The text catalog follows the working PDF and the review drafts. Visual
    /// annotation edits are applied separately only when rendering a page.
    pub(super) fn text_source(&self, cx: &gpui::App) -> Option<output::Source> {
        let shared = self.shared()?.read(cx);
        if shared.changing_bytes()
            || self.reopening()
            || self.shown_generation() != shared.generation
        {
            return None;
        }
        let source = self.copy_source(cx)?;
        if shared
            .lease()
            .as_ref()
            .map(|working| working.path.as_path())
            != source.lease.as_ref().map(|held| held.path.as_path())
        {
            return None;
        }
        Some(source)
    }

    /// A finished Optimize candidate needs the protected names and identities even while
    /// the view is catching up. Only a fresh snapshot requires the displayed revision.
    pub(super) fn copy_source(&self, cx: &gpui::App) -> Option<output::Source> {
        let view = self.document.as_ref()?;
        let shared = self.shared()?.read(cx);
        let (grant, lease) = view.revision_authority();
        let components = match &view.source {
            super::Source::Pdf(_) => None,
            super::Source::Djvu(djvu) => Some(djvu.components.clone()),
        };
        Some(output::Source {
            preview: None,
            originals: shared.originals(),
            grant,
            destination: shared
                .clean_picture()
                .map_or_else(|| shared.destination(), Path::to_owned),
            lease,
            edits: None,
            total: view.pages.len() as u32,
            owner: shared.key,
            store: cx
                .global::<crate::workspace::session::Session>()
                .store
                .clone()?,
            components,
        })
    }

    #[cfg(test)]
    pub(crate) fn output_source_for_test(&self, cx: &gpui::App) -> Option<output::Source> {
        self.output_source(cx)
    }

    pub(super) fn output_source(&self, cx: &gpui::App) -> Option<output::Source> {
        let mut source = self.text_source(cx)?;
        let view = self.document.as_ref()?;
        source.edits = self
            .shared()?
            .read(cx)
            .edits
            .as_ref()
            .map(|edits| edits.output_edits(view.pages.as_slice().into()));
        Some(source)
    }

    /// Writes `request`, whose pages were chosen on the bytes of `generation`, where the reader says.
    pub(super) fn choose_output(
        &mut self,
        request: output::Export,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_layout(request, None, generation, window, cx)
    }

    pub(super) fn choose_layout(
        &mut self,
        request: output::Export,
        clicked: Option<(output::PdfLayout, output::Source)>,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.targets_current(generation, cx) {
            return;
        }
        let (layout, source) = match clicked {
            Some((layout, source)) => (Some(layout), source),
            None => {
                let Some(source) = self.output_source(cx) else {
                    self.open_error("errors.export.writeFailed", None, cx);
                    return;
                };
                (None, source)
            }
        };
        let revision = self.pdf_revision(cx);
        let folder = crate::output::folder(&source.destination);
        let stem = source
            .destination
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let stem = if let Some(layout) = layout {
            let key = if layout.print.layout != crate::layout::ViewMode::Single
                && layout.direction != output::Direction::Ttb
            {
                "print.layoutFacing"
            } else if layout.imposed() || layout.marks {
                "zoom.sectionLayout"
            } else if request.pages.len() < source.total as usize {
                "sidebar.pages"
            } else {
                "menu.copy"
            };
            format!(
                "{stem} - {}",
                cx.global::<Settings>().active.strings.text(key)
            )
        } else {
            stem.into_owned()
        };
        let suffix = request.format.suffix();
        let name = crate::store::publication::name_with_suffix(&format!("{stem}.{suffix}"), "")
            .unwrap_or_else(|_| format!("document.{suffix}"));
        let format = request.format;
        let owner = source.owner;
        let count = request.pages.len() as u32;
        let attempt = if layout.is_some() {
            let Some(id) = self.suspend_pdf(None, window, cx) else {
                return;
            };
            Some(id)
        } else {
            None
        };
        if (layout.is_some() || format == output::Format::Pdf) && self.pane_visible {
            window.focus(&self.focus, cx);
        }
        let strings = cx.global::<Settings>().active.strings.clone();
        let readers = cx
            .global::<crate::workspace::session::Session>()
            .readers
            .clone();
        let choice = self.choose_destination(
            &folder,
            &name,
            Some(format),
            count,
            move |path, closed, words| {
                let chosen = if let Some(layout) = layout {
                    source
                        .choose_copy(closed, path, words)
                        .map(|copy| output::Chosen::Layout(copy, layout))
                        .map_err(|e| output::OutputNotice::diagnostic(e.message.clone(), e))
                } else {
                    request
                        .choose(&source, &path, words)
                        .and_then(|chosen| output::in_time(&path, closed, words).map(|()| chosen))
                };
                (chosen, source, request)
            },
            cx,
        );
        self.export._task = Some(cx.spawn_in(window, async move |viewer, cx| {
            let choice = choice.await;
            let Ok(Some((stop, (chosen, source, request)))) = viewer.update_in(cx, |viewer, window, cx| {
                let choice = if matches!(choice, Ok(Some(_))) && layout.is_some() && revision != viewer.pdf_revision(cx) {
                    Err(strings.text("errors.export.documentChanged").to_owned())
                } else { choice };
                if let Some(approved) = viewer.finish_choice(owner, choice, cx)
                    && viewer.targets_current(generation, cx) {
                    let total = if format == output::Format::MultipageTiff { count * 2 } else { count };
                    viewer.export.running = Some((Running::Engine(approved.0.clone(), format), 0, total));
                    viewer.export.asked = Some(Instant::now());
                    viewer.record(serde_json::json!({"event":"output-started","pages":count,"format":format.suffix()}));
                    return Some(approved);
                }
                viewer.finish_pdf(attempt, true, window, cx);
                None
            }) else { return };
            let pages = request.pages.clone();
            #[cfg(test)]
            crate::store::drill::point("export:chosen").unwrap();
            let (mut tell, rx) = progress_for(stop.run(), format == output::Format::MultipageTiff);
            let queue = stop.clone();
            let work = files::run(
                source.destination.clone(),
                cx.background_executor(),
                move || {
                    let open_conversion = !matches!(&chosen, Ok(output::Chosen::Layout(..)));
                    let result = match chosen {
                        Ok(chosen) => {
                            request.run(source, chosen, &stop, &strings, &mut tell)
                        }
                        Err(notice) => output::Outcome::Warning(notice),
                    };
                    drop(tell);
                    let opened = match &result {
                        output::Outcome::Saved { paths, .. }
                            if format == output::Format::Pdf && open_conversion =>
                        {
                            Some(
                                super::Opened::open(paths[0].clone(), None, readers, None)
                                    .map_err(|_| paths[0].clone()),
                            )
                        }
                        _ => None,
                    };
                    (result, opened)
                },
            );
            let progress = report_progress(viewer.clone(), cx.clone(), rx);
            let (answer, ()) = futures::join!(queue.file(work), progress);
            let (result, opened) = answer.unwrap_or((output::Outcome::Cancelled, None));
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                let asked = viewer.export.asked.take();
                let stopped = viewer
                    .export
                    .running
                    .take()
                    .and_then(|(running, ..)| running.handle().map(Stop::stopped))
                    .unwrap_or(false);
                viewer.finish_pdf(
                    attempt,
                    !matches!(&result, output::Outcome::Saved { .. }),
                    window,
                    cx,
                );
                if viewer.shared().is_none_or(|doc| doc.read(cx).key != owner) {
                    cx.notify();
                    return;
                }
                if let Some(opened) = opened {
                    match opened {
                        Ok(pdf) => viewer.open_converted(pdf, &pages, cx),
                        Err(path) => viewer.open_error("errors.file.open", Some(path), cx),
                    }
                }
                let strings = &cx.global::<Settings>().active.strings;
                viewer.export.last_result = Some(match &result {
                    output::Outcome::Saved { .. } => Ok(serde_json::json!({})),
                    output::Outcome::Warning(message) => Err(message.line.clone()),
                    output::Outcome::Cancelled => Err("The export was cancelled.".into()),
                });
                let mut detail = None;
                let action = match format {
                    output::Format::Pdf if layout.is_some_and(|l| l.combine) => {
                        Action::CombinePages
                    }
                    output::Format::Pdf if layout.is_some() => Action::ExportPdf,
                    output::Format::Pdf => Action::ConvertDjvu,
                    output::Format::MultipageTiff => Action::ExportTiff,
                    _ => Action::ExportImages,
                };
                let mut lost = false;
                let (outcome, notice, reveal) = match result {
                    output::Outcome::Saved {
                        losses,
                        signature_warning,
                        paths,
                        text_lost,
                        dpi_clamped,
                        lost_rights,
                    } => {
                        lost = lost_rights;
                        let first = paths.first().cloned();
                        let title = strings.text(match format {
                            output::Format::MultipageTiff => "export.successTiff",
                            output::Format::Pdf => "localPdf.savedUnnamed",
                            _ => "export.successImages",
                        });
                        let mut summary = title.to_owned();
                        if format == output::Format::Pdf
                            && let Some(name) = paths[0].file_name()
                        {
                            summary.push_str(" · ");
                            summary.push_str(&name.to_string_lossy());
                        }
                        if signature_warning {
                            summary.push_str(" · ");
                            summary.push_str(strings.text("pageOps.rewrittenSignatures"));
                        }
                        output::append_conversion_notes(
                            &mut summary,
                            &text_lost,
                            dpi_clamped,
                            strings,
                        );
                        let split = format == output::Format::MultipageTiff && paths.len() > 1;
                        if split {
                            summary.push_str(" · ");
                            summary.push_str(&fill(
                                strings.text("export.tiffSplit"),
                                &[("count", paths.len().to_string())],
                            ));
                        }
                        for loss in &losses {
                            summary.push_str(" · ");
                            summary.push_str(&loss_message(loss, strings));
                        }
                        let warn = !losses.is_empty()
                            || !text_lost.is_empty()
                            || dpi_clamped.is_some()
                            || split;
                        if warn {
                            crate::app_log::warn(&format!("export finished: {summary}"));
                        }
                        ("saved", Some((summary, warn, None)), first)
                    }
                    output::Outcome::Warning(message) => {
                        crate::app_log::error(&format!(
                            "export failed: {}",
                            message.diagnostic_text()
                        ));
                        detail = message.detail;
                        ("failed", Some((message.line, true, Some(action))), None)
                    }
                    output::Outcome::Cancelled => ("cancelled", None, None),
                };
                viewer.export.outcome = notice.map(|(line, warn, retry)| ExportOutcome {
                    seq: next_export_outcome_seq(),
                    description: (reveal.is_some() && format != output::Format::Pdf)
                        .then(|| strings.count("export.pageCount", count as usize)),
                    detail,
                    line,
                    warn,
                    retry,
                    reveal,
                });
                if let Some(notice) = &mut viewer.export.outcome {
                    notice.warn_about_rights(lost, strings);
                }
                viewer.record(serde_json::json!({"event":"output-finished","outcome":outcome}));
                if !stopped
                    && !matches!(outcome, "cancelled")
                    && let Some(asked) = asked
                {
                    crate::workspace::attention::job_ended(asked, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Viewer {
    /// Prints one-based `pages`, chosen on the bytes of `generation`.
    pub(super) fn start_print(
        &mut self,
        print: output::Print,
        pages: Vec<u32>,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_print(
            pages,
            generation,
            window,
            cx,
            move |source, pages, stop, progress| print.prepare(source, pages, stop, progress),
        );
    }

    pub(super) fn prepare_print(
        &mut self,
        pages: Vec<u32>,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
        prepare: impl FnOnce(
            output::Source,
            Vec<u32>,
            &Stop,
            &mut dyn FnMut(u32, u32),
        ) -> Result<output::Prepared, Error>
        + Send
        + 'static,
    ) {
        if !self.targets_current(generation, cx) {
            return;
        }
        let Some(mut source) = self.output_source(cx) else {
            self.open_error("print.failed", None, cx);
            return;
        };
        let owner = source.owner;
        let attempt = self.suspend_pdf(Some(&mut source), window, cx);
        let count = pages.len() as u32;
        let stop = Stop::default();
        self.export.outcome = None;
        self.export.print_warning = None;
        self.record(serde_json::json!({"event":"print-started","pages":pages}));
        let (mut tell, rx) = progress_for(stop.run(), false);
        let worker_stop = stop.clone();
        let (queued, preparing) = files::run(
            source.grant.path.clone(),
            cx.background_executor(),
            move || prepare(source, pages, &worker_stop, &mut tell),
        )
        .cancellable();
        self.export.running = Some((Running::PreparingPrint(stop.clone(), queued), 0, count));
        self.export._task = Some(cx.spawn_in(window, async move |viewer, cx| {
            let cancel = stop.clone();
            let executor = cx.background_executor().clone();
            let work = executor.clone().spawn(async move {
                let prepared = preparing
                    .await
                    .ok_or_else(|| Error::new("cancelled", "Print cancelled"))??;
                crate::print::queues(&cancel, &executor)
                    .await
                    .map(|queues| (prepared, queues))
            });
            let progress = report_progress(viewer.clone(), cx.clone(), rx);
            let (result, ()) = futures::join!(work, progress);
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                viewer.export.running = None;
                if stop.stopped()
                    || !viewer.accepts_input()
                    || viewer.shared().is_none_or(|doc| doc.read(cx).key != owner)
                {
                    viewer.finish_pdf(attempt, true, window, cx);
                    viewer.print_cancelled(cx);
                    return;
                }
                match result {
                    Ok((mut prepared, queues)) => {
                        prepared.attempt = attempt;
                        let warning_pages: Vec<u32> =
                            prepared.warnings.iter().map(|w| w.page).collect();
                        viewer.record(serde_json::json!({
                            "event": "print-prepared",
                            "sheets": prepared.sheets,
                            "omitted": prepared.omitted,
                            "warnings": warning_pages,
                            "queues": queues.len()
                        }));
                        if let Some(prepared) =
                            viewer.stage_prepared_print(prepared, queues, window, cx)
                        {
                            viewer.deliver_print(prepared, None, window, cx);
                        }
                    }
                    Err(error) => {
                        viewer.finish_pdf(attempt, true, window, cx);
                        viewer.print_failure(error, cx)
                    }
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn stage_prepared_print(
        &mut self,
        prepared: output::Prepared,
        queues: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<output::Prepared> {
        if !queues.is_empty() {
            self.confirm_print(prepared, queues, window, cx);
            return None;
        }
        if prepared.omitted > 0 || !prepared.warnings.is_empty() {
            let (title, description) = print_warning_copy(&prepared, cx);
            self.export.print_warning = Some((next_export_outcome_seq(), title, description));
            cx.notify();
        }
        Some(prepared)
    }

    // Windows draws each sheet itself and can still cancel between sheets. Linux
    // waits for a print service that may never answer. macOS shows its own panel.
    pub(super) fn deliver_print(
        &mut self,
        prepared: output::Prepared,
        printer: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(any(target_os = "linux", windows))]
        let parent = crate::print::dialog_parent(window);
        #[cfg(any(target_os = "linux", windows))]
        let stop = Stop::default();
        #[cfg(any(target_os = "linux", windows))]
        let running = Running::SystemPrint(Some(stop.clone()));
        #[cfg(not(any(target_os = "linux", windows)))]
        let running = Running::SystemPrint(None);
        let attempt = prepared.attempt;
        let sheets = prepared.sheets;
        let (finishing_tx, finishing_rx) = futures::channel::oneshot::channel();
        let work = cx.background_executor().spawn(async move {
            prepared.deliver(
                printer,
                #[cfg(any(target_os = "linux", windows))]
                stop,
                #[cfg(any(target_os = "linux", windows))]
                parent,
                finishing_tx,
            )
        });
        self.track_print_delivery((running, sheets, attempt), work, finishing_rx, window, cx);
    }

    fn track_print_delivery(
        &mut self,
        (running, sheets, attempt): (Running, u32, Option<u64>),
        work: impl std::future::Future<Output = Result<serde_json::Value, Error>> + 'static,
        finishing_rx: futures::channel::oneshot::Receiver<()>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.export.running = Some((running, 0, sheets));
        self.export._task = Some(cx.spawn_in(window, async move |viewer, cx| {
            let mut finishing_cx = cx.clone();
            let finishing_viewer = viewer.clone();
            let watch = async move {
                if finishing_rx.await.is_ok() {
                    let _ = finishing_viewer.update(&mut finishing_cx, |viewer, cx| {
                        if let Some((active @ Running::SystemPrint(_), ..)) =
                            &mut viewer.export.running
                        {
                            *active = Running::FinishingPrint;
                            cx.notify();
                        }
                    });
                }
            };
            let (result, ()) = futures::join!(work, watch);
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                viewer.export.running = None;
                viewer.finish_pdf(attempt, result.is_err(), window, cx);
                match result {
                    Ok(report) => {
                        let unconfirmed = report["confirmed"] == false;
                        let key = if unconfirmed {
                            "print.unconfirmed"
                        } else {
                            "print.submitted"
                        };
                        let strings = &cx.global::<Settings>().active.strings;
                        let description = report.get("reducedResolution").map(|limit| {
                            fill(
                                strings.text("print.reducedResolution"),
                                &[
                                    ("count", limit["sheets"].to_string()),
                                    ("dpi", limit["lowestDpi"].to_string()),
                                ],
                            )
                        });
                        viewer.record(serde_json::json!({"event":"print-finished","route":report["route"],"outcome":if unconfirmed {"unconfirmed"} else {"submitted"}}));
                        viewer.export.outcome = Some(ExportOutcome {
                            seq: next_export_outcome_seq(),
                            description,
                            detail: None,
                            line: strings.text(key).to_owned(),
                            warn: unconfirmed,
                            retry: None,
                            reveal: None,
                        });
                        cx.notify();
                    }
                    Err(error) if error.code == "cancelled" => viewer.print_cancelled(cx),
                    Err(error) => viewer.print_failure(error, cx),
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn print_cancelled(&mut self, cx: &mut Context<Self>) {
        self.record(serde_json::json!({"event":"print-finished","outcome":"cancelled"}));
        self.export.outcome = None;
        cx.notify();
    }

    fn print_failure(&mut self, error: Error, cx: &mut Context<Self>) {
        let detail = format!("[{}] {}", error.code, error.message);
        crate::app_log::error(&format!("print failed: {detail}"));
        self.record(
            serde_json::json!({"event":"print-finished","outcome":"failed","reason":error.code}),
        );
        let strings = &cx.global::<Settings>().active.strings;
        let message = match error.code.as_str() {
            "no-service" => strings.text("print.noService").to_owned(),
            "omitted" => strings
                .text("print.missing")
                .replace("{page}", &error.message),
            "denied" => strings.text("print.denied").to_owned(),
            _ => strings
                .text(crate::shell::catalog::file_error_key(&error).unwrap_or("print.failed"))
                .to_owned(),
        };
        self.export.outcome = Some(ExportOutcome::plain(message, true));
        cx.notify();
    }
}

fn docx_name(source: &Path) -> String {
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy())
        .filter(|stem| !stem.is_empty());
    stem.and_then(|stem| {
        crate::store::publication::name_with_suffix(&format!("{stem}.docx"), "").ok()
    })
    .unwrap_or_else(|| "document.docx".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{
        catalog::Command,
        commands::{Action, Origin},
    };
    use crate::ui::ToastTone;
    use crate::viewport::tab::tests::editable_tab;
    use std::{fs, time::Duration};

    /// The place is refused for what is there when the chooser closes, although it is free again
    /// before the worker starts. So what the worker finds there never counts as approved.
    #[gpui::test]
    fn a_destination_is_judged_when_the_chooser_closes(cx: &mut gpui::TestAppContext) {
        use crate::store::drill::testing;
        for (name, format) in [
            ("late.docx", None),
            ("late.png", Some(output::Format::Png)),
            ("late.tif", Some(output::Format::MultipageTiff)),
        ] {
            let (dir, view, cx) = editable_tab(name, cx);
            cx.executor().allow_parking();
            let dir = dir.canonicalize().unwrap();
            let path = dir.join(name);
            fs::create_dir(&path).unwrap();
            cx.update(|window, cx| {
                cx.global_mut::<crate::workspace::session::Session>().store =
                    Some(crate::store::Store::open(&dir.join("store")).unwrap());
                view.update(cx, |viewer, cx| {
                    let generation = viewer.page_targets().generation;
                    match format {
                        None => viewer.export_docx_pages(vec![1], generation, cx),
                        Some(format) => {
                            let request = output::Export {
                                format,
                                pages: vec![1],
                                conversion: Default::default(),
                                bookmarks: false,
                            };
                            viewer.choose_output(request, generation, window, cx);
                        }
                    }
                })
            });
            let folder = path.clone();
            testing::on("export:chosen", move || fs::remove_dir(&folder));
            cx.simulate_new_path_selection(|_| Some(path.clone()));
            cx.run_until_parked();
            testing::clear();
            cx.update(|_, cx| {
                let viewer = view.read(cx);
                assert!(!viewer.exporting());
                let outcome = viewer.export.outcome.as_ref().unwrap();
                let detail = outcome.detail.as_deref().unwrap_or_default();
                assert!(
                    outcome.warn && detail.contains("Expected a regular output file"),
                    "{name}: {detail}"
                );
            });
            assert!(!path.exists());
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// The name was free when the chooser gave it, so nobody was asked about the file that took it since.
    #[gpui::test]
    fn an_export_never_replaces_a_file_that_came_after_the_chooser(cx: &mut gpui::TestAppContext) {
        use crate::store::drill::testing;
        for (name, format) in [("free.docx", None), ("free.png", Some(output::Format::Png))] {
            let (dir, view, cx) = editable_tab(name, cx);
            cx.executor().allow_parking();
            let dir = dir.canonicalize().unwrap();
            let path = dir.join(name);
            cx.update(|window, cx| {
                cx.global_mut::<crate::workspace::session::Session>().store =
                    Some(crate::store::Store::open(&dir.join("store")).unwrap());
                view.update(cx, |viewer, cx| {
                    let generation = viewer.page_targets().generation;
                    match format {
                        None => viewer.export_docx_pages(vec![1], generation, cx),
                        Some(format) => {
                            let request = output::Export {
                                format,
                                pages: vec![1],
                                conversion: Default::default(),
                                bookmarks: false,
                            };
                            viewer.choose_output(request, generation, window, cx);
                        }
                    }
                })
            });
            let late = path.clone();
            testing::on("chooser-closed", move || {
                // chance-ok: the clock of the file system goes in steps, and the file must be newer
                std::thread::sleep(Duration::from_millis(30));
                fs::write(&late, b"of another program")
            });
            cx.simulate_new_path_selection(|_| Some(path.clone()));
            cx.run_until_parked();
            testing::clear();
            cx.update(|_, cx| {
                let viewer = view.read(cx);
                assert!(!viewer.exporting());
                let outcome = viewer.export.outcome.as_ref().unwrap();
                let told = [&outcome.description, &outcome.detail].map(Option::as_deref);
                let told = told.map(Option::unwrap_or_default).join(" ") + &outcome.line;
                // No engine runs here, so an export that began would fail too, for another reason.
                let changed = crate::store::replace::changed().to_string();
                assert!(outcome.warn && told.contains(&changed), "{name}: {told}");
            });
            assert_eq!(fs::read(&path).unwrap(), b"of another program", "{name}");
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn multipage_tiff_shows_the_page_count_and_the_current_phase(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            let title = |viewer: &mut Viewer, done, cx: &mut Context<Viewer>| {
                viewer.export.running = Some((
                    Running::Engine(Stop::default(), output::Format::MultipageTiff),
                    done,
                    52,
                ));
                viewer
                    .export_toast("t", &cx.entity(), cx)
                    .unwrap()
                    .title
                    .to_string()
            };
            let rendering = title(viewer, 3, cx);
            let combining = title(viewer, 29, cx);
            assert!(rendering.contains("3/26"), "{rendering}");
            assert!(combining.contains("3/26"), "{combining}");
            assert_ne!(rendering, combining);
            assert!(title(viewer, 52, cx).contains("26/26"));
        });
    }

    #[gpui::test]
    fn a_saved_export_with_a_notice_is_not_an_error(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.export.outcome = Some(ExportOutcome {
                seq: next_export_outcome_seq(),
                description: Some("26 pages".into()),
                detail: None,
                line: "TIFF exported".into(),
                warn: true,
                retry: None,
                reveal: Some(std::env::temp_dir().join("book.tiff")),
            });
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            assert_eq!(toast.tone, ToastTone::Warning);
            assert!(toast.actions.iter().any(|a| a.id.as_ref() == "export-open"));
        });
    }

    /// The print service may never answer.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_print_handed_to_the_linux_print_service_can_be_stopped(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("stop-system-print", cx);
        cx.update(|window, cx| {
            let toast = view.update(cx, |viewer, cx| {
                let prepared = output::Prepared::for_test(0, Vec::new());
                viewer.deliver_print(prepared, None, window, cx);
                viewer.export_toast("t", &cx.entity(), cx).unwrap()
            });
            assert_eq!(toast.actions.len(), 1, "Cancel");
            (toast.actions[0].on_click)(window, cx);
            let Some((Running::SystemPrint(Some(stop)), ..)) = &view.read(cx).export.running else {
                panic!("the print waits for its service");
            };
            assert!(stop.stopped());
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).export.running.is_none()));
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn only_a_print_job_still_drawing_sheets_offers_cancel(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("cancel-print-sheets", cx);
        let stop = Stop::default();
        cx.update(|window, cx| {
            let toast = view.update(cx, |viewer, cx| {
                viewer.export.running = Some((Running::SystemPrint(None), 0, 21));
                let native = viewer.export_toast("t", &cx.entity(), cx).unwrap();
                assert!(native.actions.is_empty());
                viewer.export.running = Some((Running::SystemPrint(Some(stop.clone())), 0, 21));
                viewer.export_toast("t", &cx.entity(), cx).unwrap()
            });
            assert_eq!(toast.actions.len(), 1);
            assert!(!stop.stopped());
            (toast.actions[0].on_click)(window, cx);
            assert!(stop.stopped());
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn finished_export_offers_open_and_folder_for_eight_seconds(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.export.outcome = Some(ExportOutcome {
                seq: next_export_outcome_seq(),
                description: Some("1 page".into()),
                detail: None,
                line: "TIFF exported".into(),
                warn: false,
                retry: None,
                reveal: Some(std::env::temp_dir().join("page.tiff")),
            });
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            let ids: Vec<_> = toast.actions.iter().map(|a| a.id.to_string()).collect();
            assert_eq!(ids, ["export-open", "export-reveal-in-folder"]);
            assert_eq!(toast.actions[0].icon, Some("ph:arrow-square-out"));
            assert_eq!(toast.actions[1].icon, Some("ph:folder-open"));
            assert_eq!(toast.description.as_deref(), Some("1 page"));
            assert!(!toast.show_status_icon);
            assert_eq!(toast.lifetime.duration(), Some(Duration::from_secs(8)));
        });
    }

    #[gpui::test]
    fn escape_drops_the_page_number_then_the_pen_before_stopping_export(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("escape-export", cx);
        let stop = view.update_in(cx, |viewer, window, cx| {
            window.activate_window();
            window.focus(&viewer.focus, cx);
            viewer.arm(crate::viewport::editor::Tool::Draw, cx);
            viewer.start_docx_for_test()
        });
        cx.simulate_keystrokes("2 escape enter");
        assert_eq!(cx.read(|cx| view.read(cx).page), 1);
        assert!(cx.read(|cx| view.read(cx).editor.tool.is_some()));
        assert!(!stop.stopped());
        cx.simulate_keystrokes("escape");
        assert!(cx.read(|cx| view.read(cx).editor.tool.is_none()));
        assert!(!stop.stopped());
        cx.simulate_keystrokes("escape");
        assert!(stop.stopped());
        let notice = cx.read(|cx| view.read(cx).export_toast("export", &view, cx).unwrap());
        assert_eq!(notice.title.as_ref(), "Canceling…");
        assert!(notice.actions.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn export_docx_command_while_running_cancels_instead_of_opening_dialog(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("cancel-docx-command", cx);
        let stop = Stop::default();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.export.running = Some((Running::Docx(stop.clone()), 1, 5));
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(Command::ExportDocx),
                    Origin::Menu,
                    target,
                    window,
                    cx,
                );
                assert!(
                    stop.stopped(),
                    "File -> Cancel DOCX Export must stop the running DOCX export"
                );
                assert_eq!(
                    viewer.dialog_kind(),
                    None,
                    "Cancel DOCX Export must not open another export dialog"
                );
            });
        });
        let _ = fs::remove_dir_all(dir);
    }

    /// Closing ends the export, also when the document itself stays open in another view.
    #[gpui::test]
    fn closing_asks_before_it_stops_a_running_export(cx: &mut gpui::TestAppContext) {
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let (dir, view, cx) = editable_tab("export-close", cx);
        for (running, stop) in [Running::Docx as fn(Stop) -> Running, Running::Annotations]
            .map(|running| (running, Stop::default()))
        {
            view.update(cx, |viewer, _| {
                viewer.export.running = Some((running(stop.clone()), 120, 500));
            });
            for (scope, survives) in [
                (Scope::Tab, false),
                (Scope::Tab, true),
                (Scope::Window, false),
                (Scope::Quit, false),
            ] {
                let decision = view.update_in(cx, |viewer, window, cx| {
                    viewer.may_close(scope, survives, &Confirmations::default(), window, cx)
                });
                assert_eq!(decision, Decision::Prompted, "{scope:?} {survives}");
                cx.run_until_parked();
                assert_eq!(
                    cx.read(|cx| view.read(cx).dialog_kind()),
                    Some("confirm-close")
                );
                // Enter keeps the export running.
                cx.simulate_keystrokes("enter");
                cx.run_until_parked();
                assert_eq!(cx.read(|cx| view.read(cx).dialog_kind()), None);
                assert!(!stop.stopped());
            }
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_print_the_system_has_taken_over_does_not_hold_the_close(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.export.running = Some((Running::SystemPrint(None), 0, 21));
            assert!(viewer.export_job().is_none());
            let (queued, _work) =
                files::run(PathBuf::new(), cx.background_executor(), || ()).cancellable();
            viewer.export.running = Some((Running::PreparingPrint(Stop::default(), queued), 3, 21));
            let (job, pages) = viewer.export_job().unwrap();
            assert_eq!((job.kind, pages), (JobKind::Print, None));
        });
    }

    #[gpui::test]
    fn later_print_result_does_not_keep_previous_export_reveal_action(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("stale-reveal-action", cx);
        let exported = dir.join("old-export.docx");
        view.update(cx, |viewer, cx| {
            viewer.export.outcome = Some(ExportOutcome {
                seq: next_export_outcome_seq(),
                description: None,
                detail: None,
                line: "Exported".into(),
                warn: false,
                retry: None,
                reveal: Some(exported.clone()),
            });
            let first = viewer
                .export_toast("tab-1", &cx.entity(), cx)
                .expect("first export toast");
            assert!(
                first
                    .actions
                    .iter()
                    .any(|a| a.id.as_ref() == "export-reveal-in-folder"),
                "completed export toast offers Show in Folder"
            );

            // Print is later cancelled without dismissing the earlier export toast:
            // no "Cancelled" notice appears, and the older reveal action is cleared.
            viewer.print_cancelled(cx);
            assert!(
                viewer.export_toast("tab-1", &cx.entity(), cx).is_none(),
                "cancelling print clears any earlier export toast without showing a Cancelled notice"
            );

            // A later print failure also replaces an older export without keeping its file actions.
            viewer.export.outcome = Some(ExportOutcome {
                seq: next_export_outcome_seq(),
                description: None,
                detail: None,
                line: "Exported".into(),
                warn: false,
                retry: None,
                reveal: Some(exported),
            });
            viewer.print_failure(Error::new("printer", "jam"), cx);
            let second = viewer
                .export_toast("tab-1", &cx.entity(), cx)
                .expect("failed print toast");
            assert!(
                !second
                    .actions
                    .iter()
                    .any(|a| a.id.as_ref() == "export-reveal-in-folder"
                        || a.id.as_ref() == "export-open"),
                "later print result must not offer file actions for an older exported file"
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn print_finishing_shows_finishing_and_disables_cancel_in_place(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("print-finishing", cx);
        view.update(cx, |viewer, cx| {
            viewer.export.running = Some((Running::FinishingPrint, 0, 1));
            assert!(viewer.exporting());
            assert!(viewer.export_job().is_none());
            let toast = viewer
                .export_toast("tab-1", &cx.entity(), cx)
                .expect("finishing print toast");
            let strings = cx.global::<Settings>().active.strings.clone();
            assert_eq!(toast.title.as_ref(), strings.text("pageOps.finishing"));
            assert_eq!(toast.actions.len(), 1);
            assert_eq!(
                toast.actions[0].label.as_ref(),
                strings.text("common.cancel")
            );
            assert!(
                !toast.actions[0].enabled,
                "Cancel must stay grey in its place"
            );

            // Clicking Cancel during Finishing leaves the finishing state untouched.
            viewer.cancel_export(cx);
            let still = viewer.export_toast("tab-1", &cx.entity(), cx).unwrap();
            assert_eq!(still.title.as_ref(), strings.text("pageOps.finishing"));
            assert!(!still.actions[0].enabled);
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn print_finishing_blocks_close_and_quit_until_delivery_finishes(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::close::{Changes, Confirmations, Decision, Scope};
        let (dir, view, cx) = editable_tab("print-finishing-close", cx);
        let strings = cx.read(|cx| cx.global::<Settings>().active.strings.clone());
        let all_scopes = [
            (Scope::Tab, false),
            (Scope::Tab, true),
            (Scope::Window, false),
            (Scope::Quit, false),
            (Scope::UpdateRestart, false),
        ];
        let close = |cx: &mut gpui::VisualTestContext, scope, survives, answers: &Confirmations| {
            view.update_in(cx, |viewer, window, cx| {
                viewer.may_close(scope, survives, answers, window, cx)
            })
        };

        // 1. Both successful and failed EndDoc hold Tab/Window/Quit/UpdateRestart without a Stop
        // prompt, keep disabled Cancel in place, and unblock with the result toast once finished.
        for (label, outcome, expected_key, expected_tone) in [
            (
                "submitted",
                Ok(serde_json::json!({"route": "gdi", "pages": 2})),
                "print.submitted",
                ToastTone::Success,
            ),
            (
                "failed",
                Err(Error::new("printer", "EndDoc failed")),
                "print.failed",
                ToastTone::Error,
            ),
        ] {
            let stop = Stop::default();
            let (finishing_tx, finishing_rx) = futures::channel::oneshot::channel();
            let (result_tx, result_rx) = futures::channel::oneshot::channel();
            view.update_in(cx, |viewer, window, cx| {
                viewer.track_print_delivery(
                    (Running::SystemPrint(Some(stop.clone())), 2, None),
                    async move { result_rx.await.unwrap() },
                    finishing_rx,
                    window,
                    cx,
                );
            });

            // Before EndDoc, SystemPrint(Some(stop)) prompts on Tab/Window/Quit and blocks restart.
            let mut stale_answers = Confirmations::default();
            let print_job = cx.read(|cx| view.read(cx).export_job().expect("cancellable print").0);
            stale_answers.record(&Changes {
                jobs: vec![print_job],
                ..Changes::default()
            });
            for scope in [Scope::Tab, Scope::Window, Scope::Quit] {
                assert_eq!(
                    close(cx, scope, false, &Confirmations::default()),
                    Decision::Prompted,
                    "{label}: pre-enddoc {scope:?}"
                );
                cx.run_until_parked();
                assert_eq!(
                    cx.read(|cx| view.read(cx).dialog_kind()),
                    Some("confirm-close")
                );
                cx.simulate_keystrokes("enter");
                cx.run_until_parked();
                assert!(!stop.stopped(), "{label}: pre-enddoc {scope:?}");
            }
            assert_eq!(
                close(cx, Scope::UpdateRestart, false, &Confirmations::default()),
                Decision::Blocked,
                "{label}: pre-enddoc restart"
            );

            // Transition to FinishingPrint (Windows EndDoc started in-process).
            finishing_tx.send(()).unwrap();
            cx.run_until_parked();
            view.update(cx, |viewer, cx| {
                assert!(viewer.finishing_print(), "{label}");
                assert!(viewer.holds_close_visibly(), "{label}");
                assert!(!viewer.can_restart(cx), "{label}");
                viewer.cancel_export(cx);
                assert!(!stop.stopped(), "{label}: cancel during finishing");
                let toast = viewer
                    .export_toast("tab-1", &cx.entity(), cx)
                    .expect("finishing");
                assert_eq!(toast.title.as_ref(), strings.text("pageOps.finishing"));
                assert_eq!(toast.actions.len(), 1);
                assert!(!toast.actions[0].enabled);
            });
            for (scope, survives) in all_scopes {
                for answers in [&Confirmations::default(), &stale_answers] {
                    assert_eq!(
                        close(cx, scope, survives, answers),
                        Decision::Blocked,
                        "{label}: finishing {scope:?} survives={survives}"
                    );
                }
                cx.read(|cx| {
                    let viewer = view.read(cx);
                    assert_eq!(viewer.dialog_kind(), None, "{label}: no false Stop prompt");
                    assert!(
                        viewer.is_close_blocked(scope, survives, cx),
                        "{label}: blocked {scope:?}"
                    );
                });
            }

            // Deliver EndDoc outcome: view stayed alive to show the notice and now closes freely.
            result_tx.send(outcome).unwrap();
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert!(!viewer.exporting(), "{label}");
                assert!(!viewer.finishing_print(), "{label}");
                assert!(viewer.can_restart(cx), "{label}");
                let toast = viewer.export_toast("tab-1", &view, cx).expect("outcome");
                assert_eq!(toast.title.as_ref(), strings.text(expected_key));
                assert_eq!(toast.tone, expected_tone);
            });
            for (scope, survives) in all_scopes {
                assert_eq!(
                    close(cx, scope, survives, &Confirmations::default()),
                    Decision::Ready,
                    "{label}: after finish {scope:?} survives={survives}"
                );
            }
        }

        // 2. Other print routes: PreparingPrint prompts on close, while macOS SystemPrint(None)
        // never blocks Tab/Window/Quit and still blocks UpdateRestart.
        let prep_stop = Stop::default();
        view.update(cx, |viewer, cx| {
            let (queued, _work) =
                files::run(PathBuf::new(), cx.background_executor(), || ()).cancellable();
            viewer.export.running =
                Some((Running::PreparingPrint(prep_stop.clone(), queued), 1, 2));
        });
        for scope in [Scope::Tab, Scope::Window, Scope::Quit] {
            assert_eq!(
                close(cx, scope, false, &Confirmations::default()),
                Decision::Prompted,
                "preparing {scope:?}"
            );
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(!prep_stop.stopped());
        }
        assert_eq!(
            close(cx, Scope::UpdateRestart, false, &Confirmations::default()),
            Decision::Blocked
        );

        view.update(cx, |viewer, _| {
            viewer.export.running = Some((Running::SystemPrint(None), 0, 2));
        });
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.holds_close_visibly());
            assert!(!viewer.can_restart(cx));
        });
        for (scope, survives, expected) in [
            (Scope::Tab, false, Decision::Ready),
            (Scope::Tab, true, Decision::Ready),
            (Scope::Window, false, Decision::Ready),
            (Scope::Quit, false, Decision::Ready),
            (Scope::UpdateRestart, false, Decision::Blocked),
        ] {
            assert_eq!(
                close(cx, scope, survives, &Confirmations::default()),
                expected,
                "native-panel {scope:?} survives={survives}"
            );
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn cancelled_export_and_print_notices_do_not_appear(cx: &mut gpui::TestAppContext) {
        use crate::store::drill::testing as drill;
        let (dir, view, cx) = editable_tab("no-cancelled-notices", cx);
        let dir = dir.canonicalize().unwrap();
        let strings = cx.read(|cx| cx.global::<Settings>().active.strings.clone());

        // 1-3. Print, annotations, and attachments cancelled show no notice; failures still do.
        view.update(cx, |viewer, cx| {
            viewer.print_cancelled(cx);
            assert!(viewer.export_toast("tab-1", &cx.entity(), cx).is_none());

            viewer.annotations_taken_out(Ok(None), None, cx);
            assert!(viewer.export_toast("tab-1", &cx.entity(), cx).is_none());
            let err = output::OutputNotice {
                line: "Save failed".into(),
                detail: None,
            };
            viewer.annotations_taken_out(Err(err.clone()), None, cx);
            assert!(viewer.export_toast("tab-1", &cx.entity(), cx).is_some());

            viewer.attachments_saved(Ok(None), &strings);
            assert!(viewer.export_toast("tab-1", &cx.entity(), cx).is_none());
            viewer.attachments_saved(Err(err), &strings);
            assert!(viewer.export_toast("tab-1", &cx.entity(), cx).is_some());
        });

        // 4-5. Word (DOCX) and Engine (PNG) exports cancelled after choosing leave no toast.
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("store")).unwrap());
        });
        for (name, format) in [
            ("cancelled.docx", None),
            ("cancelled.png", Some(output::Format::Png)),
        ] {
            let path = dir.join(name);
            let hold_path = if format.is_none() {
                path.clone()
            } else {
                cx.read(|cx| {
                    view.read(cx)
                        .shared()
                        .unwrap()
                        .read(cx)
                        .destination()
                        .to_path_buf()
                })
            };
            let held = std::sync::Arc::new(std::sync::Mutex::new(None));
            let slot = held.clone();
            drill::on("export:chosen", move || {
                let mut g = files::testing::Guard::new(2, Duration::from_secs(3600));
                g.hold(hold_path.clone());
                *slot.lock().unwrap() = Some(g);
                Ok(())
            });
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let generation = viewer.page_targets().generation;
                    match format {
                        None => viewer.export_docx_pages(vec![1], generation, cx),
                        Some(format) => {
                            let req = output::Export {
                                format,
                                pages: vec![1],
                                conversion: Default::default(),
                                bookmarks: false,
                            };
                            viewer.choose_output(req, generation, window, cx);
                        }
                    }
                });
            });
            cx.simulate_new_path_selection(|_| Some(path.clone()));
            cx.run_until_parked();
            drill::clear();
            view.update(cx, |viewer, cx| {
                assert!(viewer.exporting(), "{name} should be running");
                viewer.cancel_export(cx);
            });
            cx.run_until_parked();
            drop(held.lock().unwrap().take());
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert!(!viewer.exporting(), "{name}");
                assert!(viewer.export.outcome.is_none(), "{name}");
                assert!(viewer.export_toast("tab-1", &view, cx).is_none(), "{name}");
            });
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn omitted_annotations_without_queues_warn_with_toast_instead_of_modal(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("print-omit-toast", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let prepared = output::Prepared::for_test(
                    2,
                    vec![output::Warning {
                        page: 1,
                        code: "annotation-appearance-omitted".into(),
                        reason: None,
                    }],
                );
                let ready = viewer.stage_prepared_print(prepared, Vec::new(), window, cx);
                assert!(
                    ready.is_some(),
                    "omitted annotations with no CUPS queues must proceed straight to system print"
                );
                assert!(
                    viewer.controls.dialog_kind().is_none(),
                    "omitted annotations must not open a second PrintConfirm modal"
                );
                let toasts = viewer.collect_toasts("tab-1", &cx.entity(), cx);
                let warning = toasts
                    .iter()
                    .find(|t| t.id.as_ref() == "print-warning-tab-1")
                    .expect("omitted annotations must emit a warning toast");
                assert_eq!(warning.tone, ToastTone::Warning);
                assert!(
                    warning
                        .description
                        .as_deref()
                        .is_some_and(|d| d.contains('1')),
                    "warning toast should list affected page numbers: {:?}",
                    warning.description
                );
            });
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn cups_queues_still_open_print_confirm_modal(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("print-cups-modal", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let prepared = output::Prepared::for_test(0, Vec::new());
                let ready =
                    viewer.stage_prepared_print(prepared, vec!["LaserJet".into()], window, cx);
                assert!(
                    ready.is_none(),
                    "CUPS queue selection must open the chooser"
                );
                assert!(
                    viewer.controls.dialog_kind().is_some(),
                    "CUPS queues must still open Panel::PrintConfirm"
                );
            });
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn djvu_banner_dismisses_per_document_keeps_menu_action_and_resets_on_reopen(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::engine::{DjvuDocument, DjvuPageSize};
        use crate::shell::commands::Focus;

        let (dir, view, cx) = editable_tab("djvu-banner-dismiss", cx);
        cx.simulate_resize(gpui::size(px(1024.), px(720.)));

        let make_djvu_source = || {
            let size = DjvuPageSize {
                width: 1200,
                height: 1600,
                dpi: 150,
                rotation: 0,
            };
            crate::viewport_djvu::Djvu::new(DjvuDocument {
                epoch: 1,
                page_count: 1,
                doc_type: "single".into(),
                pages: vec![Some(size)],
            })
            .unwrap()
        };

        view.update(cx, |viewer, cx| {
            let (djvu, pages) = make_djvu_source();
            let doc = viewer.document.as_mut().unwrap();
            doc.source = crate::viewport::Source::Djvu(djvu);
            doc.pages = pages;
            doc.pages_generation += 1;
            cx.notify();
        });
        cx.run_until_parked();

        let banner_bounds = cx
            .debug_bounds("djvu-banner")
            .expect("DjVu document shows the floating banner");
        let text_bounds = cx
            .debug_bounds("djvu-banner-text")
            .expect("DjVu banner text renders with non-zero width");
        assert!(
            f32::from(text_bounds.size.width) > 20.0,
            "banner text must not collapse in fit-content pill: {text_bounds:?}"
        );
        let convert = cx.debug_bounds("djvu-banner-convert").unwrap();
        assert_eq!(convert.size.height, px(24.));
        assert_eq!(banner_bounds.size.height, px(34.));
        let center = cx.update(|window, _| window.viewport_size().width / 2.);
        assert!((banner_bounds.center().x - center).abs() <= px(1.));
        assert!(
            cx.update(|_, cx| view
                .read(cx)
                .sidebar_bounds
                .contains_key("djvu-banner-convert")),
            "Convert to PDF button keeps sidebar_bounds tracking"
        );
        let dismiss_bounds = cx
            .debug_bounds("djvu-banner-dismiss")
            .expect("Dismiss icon button renders inside DjVu banner");
        assert!(
            banner_bounds.contains(&dismiss_bounds.center()),
            "Dismiss button sits inside the floating pill"
        );

        // Narrow viewport switches cleanly to wrapped layout without clipping or collapsing.
        cx.simulate_resize(gpui::size(px(300.), px(720.)));
        cx.run_until_parked();
        let narrow_banner = cx
            .debug_bounds("djvu-banner")
            .expect("DjVu banner stays visible at narrow width");
        let narrow_text = cx
            .debug_bounds("djvu-banner-text")
            .expect("DjVu banner text stays visible at narrow width");
        assert!(
            f32::from(narrow_text.size.width) > 20.0,
            "narrow DjVu banner text stays readable: {narrow_text:?}"
        );
        assert!(
            narrow_banner.size.height > banner_bounds.size.height,
            "narrow DjVu banner stacks vertically instead of clipping: wide={banner_bounds:?} narrow={narrow_banner:?}"
        );

        // Restore wide viewport and click Dismiss: hides the banner while keeping File -> Convert to PDF enabled.
        cx.simulate_resize(gpui::size(px(1024.), px(720.)));
        cx.run_until_parked();
        let dismiss_bounds = cx
            .debug_bounds("djvu-banner-dismiss")
            .expect("Dismiss button renders after returning to wide viewport");
        cx.simulate_click(dismiss_bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("djvu-banner").is_none(),
            "clicking Dismiss must hide the DjVu banner"
        );
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.export.djvu_banner_dismissed);
            assert!(!viewer.sidebar_bounds.contains_key("djvu-banner-convert"));
            assert!(!viewer.sidebar_bounds.contains_key("djvu-banner-dismiss"));
            let focus: Focus = viewer.focus_state(window, cx);
            assert!(
                Action::ConvertDjvu.state(focus).enabled,
                "File -> Convert to PDF must stay enabled after dismissing the banner"
            );
        });

        // Opening a new document resets the dismiss flag so the banner shows again.
        let second_path = dir.join("second.pdf");
        fs::write(&second_path, b"%PDF-1.4\n").unwrap();
        cx.update(|_, cx| {
            let opened = cx
                .global::<crate::workspace::session::Session>()
                .readers
                .inert_pdf(
                    second_path.clone(),
                    crate::layout::PageBox {
                        view_box: [0., 0., 612., 792.],
                        rotation: 0,
                        user_unit: 1.,
                    },
                );
            view.update(cx, |viewer, cx| {
                viewer.release(cx);
                viewer.accept(opened, cx);
                assert!(
                    !viewer.export.djvu_banner_dismissed,
                    "opening a new document must clear djvu_banner_dismissed"
                );
                let (djvu, pages) = make_djvu_source();
                let doc = viewer.document.as_mut().unwrap();
                doc.source = crate::viewport::Source::Djvu(djvu);
                doc.pages = pages;
                doc.pages_generation += 1;
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("djvu-banner").is_some(),
            "opening a new document must reset the DjVu banner dismiss state and show it again"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn pdf_progress_names_the_document_being_exported(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("pdf-progress-title", cx);
        cx.simulate_accessibility_activation();
        for djvu in [false, true] {
            view.update_in(cx, |viewer, _, cx| {
                if djvu {
                    viewer.become_djvu_for_test(cx);
                }
                viewer.export.running =
                    Some((Running::Engine(Stop::default(), output::Format::Pdf), 1, 3));
                cx.notify();
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let strings = &cx.global::<Settings>().active.strings;
                let name = if djvu {
                    strings.text("djvu.overlayConverting")
                } else {
                    strings.text("print.exportPdf").trim_end_matches(['…', '.'])
                };
                assert!(
                    ui::a11y_nodes(window).values().any(|node| {
                        node["aria"]["role"] == "Dialog" && node["aria"]["label"] == name
                    }),
                    "missing progress dialog {name}"
                );
                assert!(
                    ui::a11y_nodes(window).values().any(|node| {
                        node["aria"]["role"] == "ProgressIndicator" && node["aria"]["label"] == name
                    }),
                    "the progress is not told"
                );
            });
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// A conversion covers its view with one box and no toast; the page stays
    /// where it was through the box and its cancellation.
    #[gpui::test]
    fn a_conversion_shows_one_box_over_the_unchanged_view(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("convert-overlay", cx);
        let stop = Stop::default();
        let placed = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                let document = view.read(cx).document.as_ref().unwrap();
                document.text.placement(1).map(|place| place.bounds)
            })
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.zoom = super::super::Zoom::Manual(3.);
                window.focus(&viewer.focus, cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            viewer.scroll.top = 120.;
            cx.notify();
        });
        cx.run_until_parked();
        let before = (placed(cx), cx.update(|_, cx| view.read(cx).scroll));
        view.update(cx, |viewer, cx| {
            viewer.export.running =
                Some((Running::Engine(stop.clone(), output::Format::Pdf), 1, 3));
            cx.notify();
        });
        cx.run_until_parked();
        let button = cx.debug_bounds("dialog-button-0").expect("one Cancel");
        assert!(cx.debug_bounds("dialog-button-1").is_none());
        assert_eq!(placed(cx), before.0, "the page stays behind the box");
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert!(viewer.export_toast("t", &view, cx).is_none());
            assert!(!viewer.accepts_input());
        });
        // Neither the wheel nor Tab reaches the covered view.
        cx.simulate_event(gpui::ScrollEvent {
            position: gpui::point(button.center().x, button.top() - gpui::px(200.)),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -5.)),
            ..Default::default()
        });
        cx.simulate_keystrokes("tab pagedown");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| view.read(cx).scroll), before.1);
        assert!(!stop.stopped());
        cx.simulate_keystrokes("escape");
        assert!(stop.stopped(), "Escape cancels, as in Stable");
        view.update(cx, |viewer, cx| {
            viewer.export.running = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("dialog-button-0").is_none());
        assert_eq!(
            (placed(cx), cx.update(|_, cx| view.read(cx).scroll)),
            before
        );
        let _ = fs::remove_dir_all(dir);
    }

    /// Other exports keep their toast as their only progress, and choosing a
    /// file is not opening one.
    #[gpui::test]
    fn an_image_export_keeps_its_toast_and_a_picker_shows_none(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("image-toast", cx);
        view.update(cx, |viewer, cx| {
            let quiet = viewer.collect_toasts("t", &cx.entity(), cx).len();
            viewer.controls.set_picker(true);
            assert_eq!(viewer.collect_toasts("t", &cx.entity(), cx).len(), quiet);
            viewer.controls.set_picker(false);
            viewer.export.running =
                Some((Running::Engine(Stop::default(), output::Format::Png), 1, 3));
            assert_eq!(
                viewer.collect_toasts("t", &cx.entity(), cx).len(),
                quiet + 1
            );
            assert!(viewer.conversion_dialog(cx).is_none());
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_converted_pdf_opens_at_the_same_page_and_zoom(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("converted-view", cx);
        let path = dir.join("converted.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        view.update(cx, |viewer, cx| {
            viewer.zoom = super::super::Zoom::Manual(2.);
            viewer.jump(3);
            cx.notify();
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            let pages = vec![crate::viewport::tab::tests::PAGE; 3];
            let pdf =
                crate::viewport::reader::Readers::default().inert_pdf_pages(path.clone(), pages);
            // Source pages 2 to 4 were converted: page 3 is the second.
            viewer.open_converted(pdf, &[2, 3, 4], cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.document.as_ref().unwrap().path, path);
            assert_eq!(viewer.page, 2);
            assert_eq!(viewer.zoom, super::super::Zoom::Manual(2.));
            // What is made for the new file is stored for the version that opened.
            let opened = &viewer.shared().unwrap().read(cx).scan.on_disk;
            assert_eq!(
                opened.as_ref().unwrap().file.version,
                crate::store::witness::approval(&path).unwrap()
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn stopped_print_releases_the_view_before_a_running_copy_answers(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("silent-print", cx);
        let source = cx.read(|cx| view.read(cx).document.as_ref().unwrap().grant.path.clone());
        let drive = crate::store::reach::drills::Dead::in_copies(&source);
        let (done, late) = std::sync::mpsc::channel();
        cx.update(|window, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir).unwrap());
            view.update(cx, |viewer, cx| {
                viewer.prepare_print(
                    vec![1],
                    viewer.shown_generation(),
                    window,
                    cx,
                    move |source, _, stop, _| {
                        let stop = stop.clone();
                        source.read_for_print(move |source| {
                            stop.stop();
                            crate::store::reach::drills::copy(&source.grant.path);
                            done.send(()).unwrap();
                            Ok(())
                        })?;
                        Ok(output::Prepared::for_test(0, vec![]))
                    },
                );
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.exporting());
            assert!(viewer.export.outcome.is_none());
            assert!(viewer.export_toast("tab-1", &view, cx).is_none());
        });
        drive.answer();
        late.recv_timeout(Duration::from_secs(5)).unwrap();
        cx.run_until_parked();
        cx.read(|cx| assert!(!view.read(cx).exporting()));
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn export_stalled_source_leaves_print_pending_and_the_reader_free(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("stalled-print", cx);
        let mut guard = files::testing::Guard::new(2, Duration::from_secs(3600));
        let source = cx.read(|cx| view.read(cx).document.as_ref().unwrap().grant.path.clone());
        guard.hold(source);
        cx.update(|window, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir).unwrap());
            view.update(cx, |viewer, cx| {
                viewer.prepare_print(
                    vec![1],
                    viewer.shown_generation(),
                    window,
                    cx,
                    |_, _, _, _| Err(Error::new("print", "source became available")),
                );
            });
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            assert!(
                viewer.exporting(),
                "print ran despite a blocked source folder"
            );
            viewer.cancel_export(cx);
        });
        assert_eq!(guard.waiting_count(), 0, "Stop withdraws a queued print");
        cx.run_until_parked();
        cx.read(|cx| assert!(!view.read(cx).exporting()));
        guard.release();
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn export_docx_ends_with_a_partial_receipt_for_incomplete_text(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("partial-word", cx);
        let path = dir.join("sample.pdf");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/electron/interop/print-semitic/reference.pdf"),
            &path,
        )
        .unwrap();
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("store")).unwrap());
            view.update(cx, |viewer, cx| {
                viewer.document.as_mut().unwrap().grant =
                    crate::application::grant::Grant::acquire(path).unwrap();
                viewer.export_docx_pages(vec![1], viewer.shown_generation(), cx);
            });
        });
        let output = dir.join("partial.docx");
        fs::write(&output, b"complete").unwrap();
        let sibling =
            crate::store::fsio::resolve_destination(&dir.join("partial (incomplete).docx"))
                .unwrap();
        cx.simulate_new_path_selection(|_| Some(output.clone()));
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(fs::read(&output).unwrap(), b"complete");
            assert!(sibling.exists());
            let notice = viewer.export.outcome.as_ref().unwrap();
            assert!(notice.warn && notice.line.contains("partial (incomplete).docx"));
            assert_eq!(notice.reveal.as_ref(), Some(&sibling));
            let receipt = viewer.export_result().unwrap().unwrap();
            assert_eq!(receipt["partial"], true);
            assert_eq!(receipt["name"], "partial (incomplete).docx");
            assert_eq!(receipt["unavailablePages"], serde_json::json!([1]));
        });
        let _ = fs::remove_dir_all(dir);
    }

    /// The page list takes the keys on a click and gets them back from the
    /// print dialog, so holding them is no reason to drop the print.
    #[gpui::test]
    fn a_print_goes_on_wherever_the_keys_are(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("print-page-list", cx);
        cx.update(|window, cx| {
            // Without a store there is nothing to print from.
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir).unwrap());
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                let rail = viewer.tab.sidebar.as_ref().unwrap().focuses.rail.clone();
                window.focus(&rail, cx);
            })
        });
        cx.run_until_parked();
        for moves_away in [false, true] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let generation = viewer.shown_generation();
                    // An empty selection is refused before any engine work, so
                    // only a print that was not called off reports the failure.
                    viewer.start_print(output::Print::default(), vec![], generation, window, cx);
                    assert!(viewer.export.running.is_some());
                    if moves_away {
                        let elsewhere = cx.focus_handle();
                        window.focus(&elsewhere, cx);
                    }
                })
            });
            cx.run_until_parked();
            cx.update(|_, cx| {
                let viewer = view.read(cx);
                assert!(viewer.export.running.is_none());
                assert_eq!(
                    viewer.export.outcome.as_ref().unwrap().line,
                    cx.global::<Settings>().active.strings.text("print.failed")
                );
            });
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn docx_name_bounds_long_utf8_stems_and_keeps_extension() {
        assert_eq!(docx_name(Path::new("/books/Scan.PDF")), "Scan.docx");
        assert_eq!(docx_name(Path::new("/")), "document.docx");

        let ascii = PathBuf::from(format!("/books/{}.pdf", "a".repeat(251)));
        let suggested = docx_name(&ascii);
        assert!(
            suggested.len() <= crate::store::publication::MAX_PATH_COMPONENT_BYTES,
            "suggested DOCX name {} bytes exceeds limit",
            suggested.len()
        );
        assert!(suggested.ends_with(".docx"));

        let utf8 = PathBuf::from(format!("/books/{}a.pdf", "ט".repeat(125)));
        let suggested = docx_name(&utf8);
        assert!(
            suggested.len() <= crate::store::publication::MAX_PATH_COMPONENT_BYTES,
            "suggested UTF-8 DOCX name {} bytes exceeds limit",
            suggested.len()
        );
        assert!(suggested.ends_with(".docx"));
        assert!(suggested.starts_with("ט"));
    }

    struct ResetStoreDisk {
        no_clone: bool,
        room: Option<bool>,
    }
    impl ResetStoreDisk {
        fn set(no_clone: bool, room: Option<bool>) -> Self {
            Self {
                no_clone: crate::store::fsio::NO_CLONE.replace(no_clone),
                room: crate::store::ROOM.replace(room),
            }
        }
    }
    impl Drop for ResetStoreDisk {
        fn drop(&mut self) {
            crate::store::fsio::NO_CLONE.set(self.no_clone);
            crate::store::ROOM.set(self.room);
        }
    }

    /// Real `Viewer` + `SharedDocument` + `Store` fixture for snapshot tests, optionally opened
    /// through a linked folder (symlink).
    fn open_store_viewer<'a>(
        root: &Path,
        open_path: PathBuf,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<crate::workspace::document::SharedDocument>,
        gpui::Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        use crate::pilot_edit::PilotEdit;
        use crate::viewport::TabSeed;
        use crate::workspace::document::SharedDocument;
        use crate::workspace::session::{Session, tests::test_session};
        use std::sync::Arc;

        let store = crate::store::Store::open(&root.join("store")).unwrap();
        let revision = crate::engine::file_revision(&open_path).unwrap();
        let mut edits = PilotEdit::new(open_path.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        edits.remember_content(1024 * 1024);
        let options = cx.update(|cx| {
            let options = test_session(cx);
            cx.global_mut::<Session>().store = Some(store);
            options
        });
        let (shared, viewer, cx) = {
            let mut out_shared = None;
            let (viewer, cx) = cx.add_window_view(|window, cx| {
                let shared = cx.new(|cx| {
                    let mut doc = SharedDocument::new(open_path.clone(), revision, Some(edits), cx);
                    doc.set_pages(Arc::from([crate::viewport::tab::tests::PAGE]));
                    doc.enable_draft_persistence_for_test();
                    doc
                });
                let opened = cx
                    .global::<Session>()
                    .readers
                    .inert_pdf(open_path.clone(), crate::viewport::tab::tests::PAGE);
                let seed = TabSeed {
                    tab_id: Some("tab-export".into()),
                    initial: Some(Ok(opened)),
                    shared: Some(shared.clone()),
                    ..Default::default()
                };
                out_shared = Some(shared);
                Viewer::tab(options, seed, window, cx)
            });
            (out_shared.unwrap(), viewer, cx)
        };
        cx.run_until_parked();
        (shared, viewer, cx)
    }

    fn review_page() -> crate::ocr::review::Page {
        crate::ocr::review::Page {
            number: 1,
            text: "Helo Wold".into(),
            incomplete: false,
            layout: None,
            word_map: None,
            digest: "reading".into(),
        }
    }

    /// Real output snapshots after the first correction, a byte-changing revision, Undo to the
    /// original, Save in between, and Undo back to the original after Save: tested with and
    /// without cloning, and both directly and through a linked folder.
    #[gpui::test]
    fn output_snapshot_after_first_correction_undo_and_save(cx: &mut gpui::TestAppContext) {
        use crate::history::ledger::Direction;
        use crate::ocr::review::Choice;
        use crate::pilot_edit::{NoteDrafts, Step};
        use crate::viewport::TabSeed;
        use crate::workspace::document::SaveIntent;
        use crate::workspace::session::Session;
        use std::sync::Arc;

        let link_modes: &[bool] = if cfg!(unix) { &[false, true] } else { &[false] };
        let page = review_page();
        let mut original = crate::whiteboard::build_blank_pdf(1);
        original.extend_from_slice(b"\n% original-v1\n");
        let mut revised = crate::whiteboard::build_blank_pdf(1);
        revised.extend_from_slice(b"\n% revised-v2\n");

        for &(no_clone, expect_r1) in &[(false, true), (true, true), (true, false)] {
            for &linked_folder in link_modes {
                let _disk = ResetStoreDisk::set(no_clone, Some(expect_r1));
                let tag = format!("export-matrix-nc{no_clone}-r1{expect_r1}-link{linked_folder}");
                let base = crate::store::testing::scratch(&tag);
                let folder = base.join("folder");
                fs::create_dir(&folder).unwrap();
                let real_book = folder.join("Book.pdf");
                fs::write(&real_book, &original).unwrap();
                let open_path = if linked_folder {
                    #[cfg(unix)]
                    {
                        let link = base.join("link");
                        std::os::unix::fs::symlink(&folder, &link).unwrap();
                        link.join("Book.pdf")
                    }
                    #[cfg(not(unix))]
                    {
                        real_book.clone()
                    }
                } else {
                    real_book.clone()
                };

                let (shared, viewer, view) = open_store_viewer(&base, open_path, cx);

                // 1. First correction (review draft) creates the store directory (cloned on APFS
                // or copied by keep_copy when NO_CLONE is set). Both the pane and a split clone
                // produce real snapshots of the exact bytes on screen.
                shared.update(view, |doc, cx| {
                    doc.edit_review(
                        &page,
                        |draft| draft.edit(0, "Help".into(), Choice::Auto),
                        cx,
                    );
                });
                view.run_until_parked();
                let dir_id = view.update(|_, cx| {
                    shared
                        .read(cx)
                        .directory()
                        .expect("first correction must persist a store directory")
                });
                let r1_on_disk = base
                    .join("store")
                    .join("documents")
                    .join(&dir_id)
                    .join("r1.pdf");
                assert_eq!(
                    r1_on_disk.is_file(),
                    expect_r1,
                    "{tag}: unexpected r1.pdf presence after first correction"
                );
                view.update(|window, cx| {
                    let source = viewer
                        .read(cx)
                        .output_source_for_test(cx)
                        .expect("source after first correction");
                    assert!(source.lease.is_none());
                    assert_eq!(source.snapshot_bytes_for_test().unwrap(), original, "{tag}");

                    let split_opened = viewer.read(cx).opened_clone().expect("opened clone");
                    let seed = TabSeed {
                        initial: Some(Ok(split_opened)),
                        shared: Some(shared.clone()),
                        ..Default::default()
                    };
                    let split = cx.new(|cx| {
                        Viewer::tab(
                            crate::viewport::tab::tests::test_options(),
                            seed,
                            window,
                            cx,
                        )
                    });
                    let split_source = split
                        .read(cx)
                        .output_source_for_test(cx)
                        .expect("split source after first correction");
                    assert_eq!(
                        split_source.snapshot_bytes_for_test().unwrap(),
                        original,
                        "{tag}"
                    );
                });

                // Helper: register an inert reader for the current view_path so reopen completes
                // without an external evb-engine process, keeping the real grant + lease pairing.
                // Return the `Opened` handle so the weak entry stays alive until reopen claims it.
                let register_inert =
                    |view: &mut gpui::VisualTestContext| -> (PathBuf, crate::viewport::Opened) {
                        view.update(|_, cx| {
                            let path = shared.read(cx).view_path();
                            let held = cx
                                .global::<Session>()
                                .readers
                                .inert_pdf(path.clone(), crate::viewport::tab::tests::PAGE);
                            (path, held)
                        })
                    };

                // 2. Apply a byte-changing revision (r2.pdf). While reopen is paused, print/export
                // refuses so older bytes are never exported; after reopen it snapshots r2.pdf.
                let candidate = base.join("revised.pdf");
                fs::write(&candidate, &revised).unwrap();
                let gate = view.update(|_, cx| cx.global::<Session>().readers.push_open_gate());
                let (mut edits, revision) = view.update(|_, cx| {
                    let doc = shared.read(cx);
                    let rev = viewer
                        .read(cx)
                        .document
                        .as_ref()
                        .unwrap()
                        .revision
                        .to_string();
                    (doc.edits.clone().unwrap(), rev)
                });
                let basis = edits.ocr_basis().unwrap();
                let adopted = edits
                    .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
                    .unwrap();
                edits.ocr_adopted(adopted);
                view.update(|_, cx| {
                    shared.update(cx, |doc, cx| doc.set_edits("tab-export", edits, cx));
                });
                let (r2_path, _hold_r2) = register_inert(view);
                // Reopen is gated in flight: no older bytes may be exported.
                view.update(|_, cx| {
                    assert!(
                        viewer.read(cx).output_source_for_test(cx).is_none(),
                        "{tag}: must refuse while reopening r2"
                    );
                });
                gate.send(Ok(())).unwrap();
                view.run_until_parked();
                drop(_hold_r2);
                view.update(|_, cx| {
                    let source = viewer
                        .read(cx)
                        .output_source_for_test(cx)
                        .expect("source on r2");
                    assert_eq!(source.grant.path, r2_path, "{tag}");
                    assert_eq!(
                        source.lease.as_ref().map(|lease| &lease.path),
                        Some(&r2_path),
                        "{tag}"
                    );
                    assert_eq!(source.snapshot_bytes_for_test().unwrap(), revised, "{tag}");
                });

                // Helper: run one real Undo or Redo file step and let the viewer reopen it.
                let run_file_step = |direction: Direction, view: &mut gpui::VisualTestContext| {
                    let task = shared.update(view, |doc, cx| {
                        let step = doc
                            .edits
                            .as_mut()
                            .unwrap()
                            .begin_step(direction, false)
                            .unwrap();
                        let Step::File(ticket) = step else {
                            panic!("expected file step for {direction:?}");
                        };
                        doc.run_step(*ticket, None, cx).unwrap()
                    });
                    let gate = view.update(|_, cx| cx.global::<Session>().readers.push_open_gate());
                    view.run_until_parked();
                    assert!(
                        futures::FutureExt::now_or_never(task)
                            .expect("step finished")
                            .is_ok()
                    );
                    let (next_path, _hold_next) = register_inert(view);
                    view.update(|_, cx| {
                        assert!(
                            viewer.read(cx).output_source_for_test(cx).is_none(),
                            "{tag}: must refuse before reopen after {direction:?}"
                        );
                    });
                    gate.send(Ok(())).unwrap();
                    view.run_until_parked();
                    drop(_hold_next);
                    next_path
                };

                // 3. Undo to the original (before Save): snapshots original bytes with no lease.
                let undone_path = run_file_step(Direction::Undo, view);
                view.update(|_, cx| {
                    let source = viewer
                        .read(cx)
                        .output_source_for_test(cx)
                        .expect("source after undo to original");
                    assert_eq!(source.grant.path, undone_path, "{tag}");
                    assert!(source.lease.is_none(), "{tag}");
                    assert_eq!(source.snapshot_bytes_for_test().unwrap(), original, "{tag}");
                });

                // 4. Redo to r2.pdf, then Save in between: snapshots saved bytes with no lease.
                let redone_path = run_file_step(Direction::Redo, view);
                assert_eq!(redone_path, r2_path);
                let ticket = view.update(|_, cx| {
                    let rev = viewer
                        .read(cx)
                        .document
                        .as_ref()
                        .unwrap()
                        .revision
                        .to_string();
                    shared.update(cx, |doc, cx| {
                        doc.begin_save(
                            SaveIntent::Save,
                            &rev,
                            Arc::from([crate::viewport::tab::tests::PAGE]),
                            cx,
                        )
                        .unwrap()
                        .unwrap()
                    })
                });
                let done = ticket.run();
                let gate = view.update(|_, cx| cx.global::<Session>().readers.push_open_gate());
                shared.update(view, |doc, cx| {
                    assert_eq!(
                        doc.finish_save(done, cx).unwrap(),
                        crate::pilot_edit::Saved::Done
                    );
                });
                let (saved_path, _hold_saved) = register_inert(view);
                gate.send(Ok(())).unwrap();
                view.run_until_parked();
                drop(_hold_saved);
                assert_eq!(fs::read(&real_book).unwrap(), revised, "{tag}");
                view.update(|_, cx| {
                    let source = viewer
                        .read(cx)
                        .output_source_for_test(cx)
                        .expect("source after save");
                    assert_eq!(source.grant.path, saved_path, "{tag}");
                    assert!(source.lease.is_none(), "{tag}");
                    assert_eq!(source.snapshot_bytes_for_test().unwrap(), revised, "{tag}");
                });

                // 5. Undo to the original AFTER Save: destination holds `revised`, so the view
                // reopens leased `r1.pdf` and snapshots the exact original pre-Save bytes.
                let r1_after_save = run_file_step(Direction::Undo, view);
                view.update(|_, cx| {
                    let source = viewer
                        .read(cx)
                        .output_source_for_test(cx)
                        .expect("source after post-save undo");
                    assert_eq!(source.grant.path, r1_after_save, "{tag}");
                    assert_eq!(
                        source.lease.as_ref().map(|lease| &lease.path),
                        Some(&r1_after_save),
                        "{tag}"
                    );
                    assert_eq!(source.snapshot_bytes_for_test().unwrap(), original, "{tag}");
                });

                let _ = fs::remove_dir_all(base);
            }
        }
    }

    /// If the original file moves away before the first correction, the first draft creates a
    /// leased working copy (`r1.pdf`). The pane reopens `r1.pdf` and snapshots it cleanly instead
    /// of joining the old reader grant with the new working lease.
    #[gpui::test]
    fn first_draft_after_external_move_reopens_working_copy_and_snapshots_it(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ocr::review::Choice;
        use crate::workspace::session::Session;

        let link_modes: &[bool] = if cfg!(unix) { &[false, true] } else { &[false] };
        let page = review_page();
        let mut original = crate::whiteboard::build_blank_pdf(1);
        original.extend_from_slice(b"\n% moved-original\n");

        for &linked_folder in link_modes {
            let tag = format!("first-draft-moved-link{linked_folder}");
            let base = crate::store::testing::scratch(&tag);
            let folder = base.join("folder");
            fs::create_dir(&folder).unwrap();
            let real_book = folder.join("Book.pdf");
            fs::write(&real_book, &original).unwrap();
            let open_path = if linked_folder {
                #[cfg(unix)]
                {
                    let link = base.join("link");
                    std::os::unix::fs::symlink(&folder, &link).unwrap();
                    link.join("Book.pdf")
                }
                #[cfg(not(unix))]
                {
                    real_book.clone()
                }
            } else {
                real_book.clone()
            };

            let (shared, viewer, view) = open_store_viewer(&base, open_path, cx);
            // Move the file away before the first correction.
            fs::rename(&real_book, folder.join("Renamed.pdf")).unwrap();

            // Pause reopen so we can register the inert reader for the newly created r1.pdf.
            let gate = view.update(|_, cx| cx.global::<Session>().readers.push_open_gate());
            shared.update(view, |doc, cx| {
                doc.edit_review(
                    &page,
                    |draft| draft.edit(0, "Help".into(), Choice::Auto),
                    cx,
                );
            });
            view.run_until_parked();

            // Before reopen finishes, SharedDocument owns r1.pdf and print/export is refused.
            let (r1_path, _hold_r1) = view.update(|_, cx| {
                let doc = shared.read(cx);
                assert_eq!(doc.generation, 1, "{tag}");
                let lease = doc.lease().expect("r1 working lease");
                assert!(
                    viewer.read(cx).output_source_for_test(cx).is_none(),
                    "{tag}: must refuse while view still holds the old grant"
                );
                let held = cx
                    .global::<Session>()
                    .readers
                    .inert_pdf(lease.path.clone(), crate::viewport::tab::tests::PAGE);
                (lease.path.clone(), held)
            });

            gate.send(Ok(())).unwrap();
            view.run_until_parked();
            drop(_hold_r1);

            // After reopen, grant and lease come from the reopened reader revision and snapshot ok.
            view.update(|_, cx| {
                let source = viewer
                    .read(cx)
                    .output_source_for_test(cx)
                    .expect("source after reopen on r1");
                assert_eq!(source.grant.path, r1_path, "{tag}");
                assert_eq!(
                    source.lease.as_ref().map(|lease| &lease.path),
                    Some(&r1_path),
                    "{tag}"
                );
                assert_eq!(source.snapshot_bytes_for_test().unwrap(), original, "{tag}");
            });

            let _ = fs::remove_dir_all(base);
        }
    }

    // Run the same saved-notice check in ordinary CI with the wire result
    // from pdf-page-ops' named-action fixture, and against an installed engine.
    #[cfg(unix)]
    #[test]
    fn editable_export_carries_the_engine_report_through_publication() {
        let dir = tempfile::tempdir().unwrap();
        let runner = dir.path().join("viewer-test");
        crate::test_exec::copy_executable(&std::env::current_exe().unwrap(), &runner);
        crate::test_exec::write_script(
            &dir.path().join("evb-engine"),
            r#"#!/usr/bin/env python3
import json, os, sys
req = json.loads(sys.stdin.readline())
op = req["job"]["options"]["operation"]
out = None
if op == "readPageSizes":
    count = 1 if os.path.basename(req["inputs"][0]) == "output" else 2
    data = dict(pageCount=count, pages=[
        dict(pageNumber=i+1, xPoints=0, yPoints=0, widthPoints=612, heightPoints=792, rotation=0, userUnit=1)
        for i in range(count)])
elif op == "extractPages":
    assert req["job"]["options"]["pages"] == [1]
    data = dict(disabledActions=[dict(input=0, action=a) for a in ("reset","visibility")])
    out = "job/output"
    os.makedirs(os.path.join(req["scratch"], "job"), exist_ok=True)
    with open(os.path.join(req["scratch"], out), "wb") as f:
        f.write(b"%PDF-1.7\n% subset\n")
else:
    data = dict(isSigned=False)
print(json.dumps(dict(type="result", result=dict(output=out, report=dict(data=data)))))
"#,
        );
        let result = std::process::Command::new(runner)
            .args([
                "--ignored",
                "--exact",
                "viewport::export::tests::editable_subset_disabled_actions_child",
                "--nocapture",
            ])
            .env("TMPDIR", dir.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && stdout.contains("1 passed"),
            "{stdout} {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn editable_subset_disabled_actions_child(cx: &mut gpui::TestAppContext) {
        let base = crate::store::testing::scratch("editable-subset");
        let book = base.join("form.pdf");
        crate::pilot_edit::page_process_tests::write_pdf(&book, vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R] >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 612 792] >>".into(),
            "<< /Type /Page /Parent 2 0 R /Annots [5 0 R 7 0 R 8 0 R] >>".into(),
            "<< /Type /Page /Parent 2 0 R /Annots [6 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (kept) /P 3 0 R /Rect [10 10 20 20] >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (removed) /P 4 0 R /Rect [10 10 20 20] >>".into(),
            "<< /Type /Annot /Subtype /Link /P 3 0 R /Rect [30 30 40 40] /A << /S /Hide /T (removed) >> >>".into(),
            "<< /Type /Annot /Subtype /Link /P 3 0 R /Rect [50 50 60 60] /A << /S /ResetForm /Fields [(removed)] >> >>".into(),
        ]);
        let (_, viewer, view) = open_store_viewer(&base, book.clone(), cx);
        let (source, strings) = view.read(|cx| {
            let mut source = viewer.read(cx).text_source(cx).unwrap();
            source.total = 2;
            (source, cx.global::<Settings>().active.strings.clone())
        });
        let extracted = base.join("extract.pdf");
        let copy = source
            .choose_copy(SystemTime::now(), extracted.clone(), &strings)
            .unwrap();
        let reference = source
            .extract(
                vec![0],
                Default::default(),
                copy,
                &strings,
                &Stop::default(),
            )
            .unwrap();
        let notice = losses_in_files(&reference.losses, &strings);
        for (name, pages, subset) in [("one.pdf", vec![1], true), ("all.pdf", vec![1, 2], false)] {
            let dest = base.join(name);
            viewer.update_in(view, |viewer, window, cx| {
                viewer.open_output(Action::ExportPdf, window, cx);
                let request = output::Export {
                    format: output::Format::Pdf,
                    pages,
                    conversion: Default::default(),
                    bookmarks: false,
                };
                viewer.choose_layout(
                    request,
                    Some((Default::default(), source.clone())),
                    viewer.shown_generation(),
                    window,
                    cx,
                );
            });
            view.simulate_new_path_selection(|_| Some(dest.clone()));
            view.run_until_parked();
            view.read(|cx| {
                let saved = viewer
                    .read(cx)
                    .export
                    .outcome
                    .as_ref()
                    .expect("saved notice");
                assert_eq!(saved.reveal.as_ref(), Some(&dest), "{}", saved.line);
                assert_eq!(saved.warn, subset, "{}", saved.line);
                for key in ["pageOps.resetDisabled", "pageOps.visibilityDisabled"] {
                    assert!(notice.contains(strings.text(key)), "{notice}");
                    assert_eq!(
                        saved.line.contains(strings.text(key)),
                        subset,
                        "{}",
                        saved.line
                    );
                }
            });
            let bytes = fs::read(dest).unwrap();
            if subset {
                assert_ne!(bytes, fs::read(&book).unwrap());
                assert!(!fs::read(&extracted).unwrap().is_empty());
            } else {
                assert_eq!(bytes, fs::read(&book).unwrap());
            }
        }
        let _ = fs::remove_dir_all(base);
    }

    #[gpui::test]
    fn djvu_banner_opens_small_convert_dialog_and_hides_export_pdf(cx: &mut gpui::TestAppContext) {
        use crate::shell::{
            commands::{Action, Focus},
            menus::{self, MenuContext},
        };
        use crate::ui::tokens;
        use gpui::{Modifiers, px, size};

        let (dir, view, cx) = editable_tab("djvu-banner-small-dialog", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        view.update_in(cx, |viewer, _, cx| {
            viewer.become_djvu_for_test(cx);
        });
        cx.run_until_parked();

        // Export PDF is PDF-only; Convert to PDF replaces it in menus for DjVu.
        cx.update(|window, cx| {
            let focus: Focus = view.read(cx).focus_state(window, cx);
            assert!(!focus.pdf);
            assert!(
                !Action::ExportPdf.state(focus).visible,
                "Export PDF must be hidden on DjVu"
            );
            assert!(
                Action::ConvertDjvu.state(focus).visible
                    && Action::ConvertDjvu.state(focus).enabled,
                "Convert to PDF must be available on DjVu"
            );
            let strings = &cx.global::<Settings>().active.strings;
            let file_actions = |focus: Focus| -> Vec<Action> {
                let menus = menus::build(
                    MenuContext {
                        focus,
                        has_window: true,
                        is_mac: false,
                        text_edit: None,
                        scan_undo: false,
                        scan_redo: false,
                        updates_supported: false,
                        recent: vec![],
                        move_targets: vec![],
                        merge_targets: vec![],
                        has_other_windows: false,
                    },
                    strings,
                );
                let file = menus
                    .iter()
                    .find(|m| m.name.as_ref() == strings.text("menu.file"))
                    .expect("File menu");
                file.items
                    .iter()
                    .filter_map(|item| match item {
                        gpui::MenuItem::Action { action, .. } => {
                            Action::from_gpui_action(action.as_ref())
                        }
                        _ => None,
                    })
                    .collect()
            };
            let djvu_file = file_actions(focus);
            assert!(djvu_file.contains(&Action::ConvertDjvu));
            assert!(!djvu_file.contains(&Action::ExportPdf));
            let pdf_file = file_actions(Focus { pdf: true, ..focus });
            assert!(pdf_file.contains(&Action::ExportPdf));
            assert!(!pdf_file.contains(&Action::ConvertDjvu));
        });

        // Clicking ExportPdf directly on DjVu does not open a dialog.
        view.update_in(cx, |viewer, window, cx| {
            viewer.open_output(Action::ExportPdf, window, cx);
            assert!(
                viewer.output_dialog_ids_for_test().is_none(),
                "ExportPdf must not open on a DjVu document"
            );
        });

        // Clicking the DjVu banner button opens the small Convert DjVu to PDF window.
        let banner_btn = cx
            .debug_bounds("djvu-banner-convert")
            .expect("DjVu banner Convert button");
        cx.simulate_click(banner_btn.center(), Modifiers::none());
        cx.run_until_parked();

        assert!(cx.debug_bounds("djvu-convert-meta").is_some());
        assert!(cx.debug_bounds("dialog-button-0").is_some());
        assert!(cx.debug_bounds("dialog-button-1").is_some());
        assert!(
            cx.debug_bounds("dialog-button-2").is_none(),
            "DjVu Convert dialog must not show the PDF Export Print-this-layout button"
        );
        let body = cx.debug_bounds("dialog-body").expect("dialog body");
        assert!(
            f32::from(body.size.width) <= tokens::MODAL_MAX_WIDTH + 1.0,
            "DjVu Convert dialog must keep its compact width, got {:?}",
            body.size.width
        );
        cx.read(|cx| {
            let ids = view
                .read(cx)
                .output_dialog_ids_for_test()
                .expect("DjVu Convert dialog open");
            assert!(
                !ids.iter()
                    .any(|id| id == "Layout" || id == "Paper" || id == "PrintLayout"),
                "unexpected PDF layout rows in DjVu Convert: {ids:?}"
            );
            assert!(ids.iter().any(|id| id == "Conversion"));
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn djvu_banner_conversion_opens_optimized_pdf_and_handles_range_replace_cancel_and_open_error(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::{Opened, Source, TabSeed};
        use crate::workspace::session::{Session, tests::test_session};
        use gpui::{Modifiers, px, size};

        cx.executor().allow_parking();
        let base = crate::store::testing::scratch("djvu-banner-real");
        let djvu_path = base.join("sample.djvu");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/djvu/sources/browser-tiff-5-pages.djvu"),
            &djvu_path,
        )
        .unwrap();
        let store = crate::store::Store::open(&base.join("store")).unwrap();
        let (options, readers) = cx.update(|cx| {
            let options = test_session(cx);
            cx.global_mut::<Session>().store = Some(store);
            let readers = cx.global::<Session>().readers.clone();
            (options, readers)
        });
        let opened = Opened::open(djvu_path.clone(), None, readers.clone(), None).unwrap();
        let (viewer, view) = cx.add_window_view(|window, cx| {
            Viewer::tab(
                options,
                TabSeed {
                    tab_id: Some("tab-djvu-real".into()),
                    initial: Some(Ok(opened)),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        view.simulate_resize(size(px(1280.), px(800.)));
        view.update(|window, _| window.activate_window());
        view.run_until_parked();

        let reopen_djvu = |viewer: &gpui::Entity<Viewer>,
                           view: &mut gpui::VisualTestContext,
                           page: usize,
                           zoom: f64| {
            let opened = Opened::open(djvu_path.clone(), None, readers.clone(), None).unwrap();
            viewer.update_in(view, |v, _, cx| {
                v.release(cx);
                v.accept(opened, cx);
                v.zoom = super::super::Zoom::Manual(zoom);
                v.jump(page);
                cx.notify();
            });
            view.run_until_parked();
        };

        let click_banner_and_wait_meta = |view: &mut gpui::VisualTestContext| {
            let banner = view
                .debug_bounds("djvu-banner-convert")
                .expect("DjVu banner Convert button");
            view.simulate_click(banner.center(), Modifiers::none());
            view.run_until_parked();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                if view.read(|cx| viewer.read(cx).output_dialog_djvu_ready_for_test()) {
                    break;
                }
                std::thread::yield_now();
                view.run_until_parked();
            }
            assert!(
                view.read(|cx| viewer.read(cx).output_dialog_djvu_ready_for_test()),
                "DjVu metadata should finish loading"
            );
        };

        let wait_until_idle = |view: &mut gpui::VisualTestContext| {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while std::time::Instant::now() < deadline {
                if !view.read(|cx| viewer.read(cx).exporting()) {
                    break;
                }
                std::thread::yield_now();
                view.run_until_parked();
            }
            view.run_until_parked();
            assert!(!view.read(|cx| viewer.read(cx).exporting()));
        };

        // 1. Full conversion from the banner: opens PDF in same tab, keeps page & zoom, runs optimize.
        // browser-tiff-5-pages.djvu pages are 512 px @ 300 DPI (~123 pt), so 5.0× fills the pane.
        viewer.update_in(view, |v, _, cx| {
            v.zoom = super::super::Zoom::Manual(5.0);
            v.jump(3);
            cx.notify();
        });
        view.run_until_parked();
        view.read(|cx| assert_eq!(viewer.read(cx).page, 3));
        click_banner_and_wait_meta(view);
        assert!(view.debug_bounds("dialog-button-2").is_none());
        let convert_btn = view
            .debug_bounds("dialog-button-1")
            .expect("Convert button");
        view.simulate_click(convert_btn.center(), Modifiers::none());
        view.run_until_parked();
        assert!(view.did_prompt_for_new_path());
        let out_all = base.join("all.pdf");
        view.simulate_new_path_selection(|_| Some(out_all.clone()));
        wait_until_idle(view);
        view.read(|cx| {
            let v = viewer.read(cx);
            let doc = v.document.as_ref().expect("converted PDF open");
            assert!(
                matches!(doc.source, Source::Pdf(_)),
                "tab must switch to the converted PDF"
            );
            assert_eq!(doc.path, out_all);
            assert_eq!(doc.pages.len(), 5);
            assert_eq!(v.page, 3);
            assert_eq!(v.zoom, super::super::Zoom::Manual(5.0));
            let toast = v.export_toast("t", &viewer, cx).expect("saved toast");
            assert!(
                !toast.actions.iter().any(|a| a.id.as_ref() == "export-open"),
                "converted PDF is already open in this tab"
            );
            assert!(
                toast
                    .actions
                    .iter()
                    .any(|a| a.id.as_ref() == "export-reveal-in-folder"),
                "converted PDF toast still offers Reveal in Folder"
            );
        });
        // Re-running lossless-rewrite must not shrink an already-optimized converted PDF.
        let saved_len = fs::metadata(&out_all).unwrap().len();
        assert!(saved_len > 0);
        let rewrite = crate::jobs::app()
            .unwrap()
            .run_named(
                crate::jobs::Spec {
                    owner: 1,
                    inputs: vec![out_all.clone()],
                    job: serde_json::json!({"kind":"pdf-structure","options":{"kind":"lossless-rewrite"}}),
                    storage: crate::jobs::Storage::Scratch,
                },
                None,
                &Stop::default(),
                &mut |_, _| {},
            )
            .unwrap();
        if let Some(candidate) = rewrite.0 {
            let candidate_len = fs::metadata(&candidate.path).unwrap().len();
            assert!(
                saved_len <= candidate_len,
                "converted PDF ({saved_len} B) should already be optimized (lossless-rewrite gave {candidate_len} B)"
            );
        }

        // 2. Page range 2-4 from page 3 at zoom 4.5 -> opens 3-page PDF at page 2, zoom 4.5.
        reopen_djvu(&viewer, view, 3, 4.5);
        view.read(|cx| assert_eq!(viewer.read(cx).page, 3));
        click_banner_and_wait_meta(view);
        let range_radio = view.debug_bounds("output-row-2").expect("Range radio");
        view.simulate_click(range_radio.center(), Modifiers::none());
        view.run_until_parked();
        view.simulate_input("2-4");
        view.run_until_parked();
        let convert_btn = view
            .debug_bounds("dialog-button-1")
            .expect("Convert button");
        view.simulate_click(convert_btn.center(), Modifiers::none());
        view.run_until_parked();
        let out_range = base.join("range.pdf");
        view.simulate_new_path_selection(|_| Some(out_range.clone()));
        wait_until_idle(view);
        view.read(|cx| {
            let v = viewer.read(cx);
            let doc = v.document.as_ref().expect("range PDF open");
            assert!(matches!(doc.source, Source::Pdf(_)));
            assert_eq!(doc.path, out_range);
            assert_eq!(doc.pages.len(), 3);
            assert_eq!(v.page, 2);
            assert_eq!(v.zoom, super::super::Zoom::Manual(4.5));
        });

        // 3. Replacing an existing file of that name replaces it cleanly and opens it.
        reopen_djvu(&viewer, view, 1, 1.0);
        let out_replace = base.join("replace.pdf");
        fs::write(&out_replace, b"older pdf bytes").unwrap();
        click_banner_and_wait_meta(view);
        let convert_btn = view
            .debug_bounds("dialog-button-1")
            .expect("Convert button");
        view.simulate_click(convert_btn.center(), Modifiers::none());
        view.run_until_parked();
        view.simulate_new_path_selection(|_| Some(out_replace.clone()));
        wait_until_idle(view);
        assert!(!base.join("replace (original).pdf").exists());
        view.read(|cx| {
            let doc = viewer
                .read(cx)
                .document
                .as_ref()
                .expect("replaced PDF open");
            assert!(matches!(doc.source, Source::Pdf(_)));
            assert_eq!(doc.path, out_replace);
            assert_eq!(doc.pages.len(), 5);
        });

        // 4. Cancelled file picker stays on the DjVu with no error.
        reopen_djvu(&viewer, view, 2, 1.0);
        click_banner_and_wait_meta(view);
        let convert_btn = view
            .debug_bounds("dialog-button-1")
            .expect("Convert button");
        view.simulate_click(convert_btn.center(), Modifiers::none());
        view.run_until_parked();
        view.simulate_new_path_selection(|_| None);
        wait_until_idle(view);
        viewer.update_in(view, |v, _, cx| {
            let doc = v.document.as_ref().expect("DjVu still open");
            assert!(matches!(doc.source, Source::Djvu(_)));
            assert_eq!(doc.path, djvu_path);
            assert!(v.output_dialog_ids_for_test().is_none());
            assert!(v.notice(cx).is_none());
        });

        // 5. Failed opening of the saved PDF keeps the DjVu open and reports errors.file.open.
        reopen_djvu(&viewer, view, 2, 1.0);
        let out_broken = base.join("broken.pdf");
        let corrupt = out_broken.clone();
        crate::store::drill::testing::on("export-plan-removed", move || {
            fs::write(&corrupt, b"not a valid pdf")?;
            Ok(())
        });
        click_banner_and_wait_meta(view);
        let convert_btn = view
            .debug_bounds("dialog-button-1")
            .expect("Convert button");
        view.simulate_click(convert_btn.center(), Modifiers::none());
        view.run_until_parked();
        view.simulate_new_path_selection(|_| Some(out_broken.clone()));
        wait_until_idle(view);
        crate::store::drill::testing::clear();
        viewer.update_in(view, |v, _, cx| {
            let doc = v.document.as_ref().expect("DjVu stays open on open error");
            assert!(matches!(doc.source, Source::Djvu(_)));
            assert_eq!(doc.path, djvu_path);
            let toast = v.notice(cx).expect("open error notice");
            assert!(
                toast.title.contains(
                    cx.global::<Settings>()
                        .active
                        .strings
                        .text("errors.file.open")
                ),
                "unexpected error toast: {:?}",
                toast.title
            );
        });

        let _ = fs::remove_dir_all(base);
    }

    /// Print and export never read older bytes than the reader sees: refused while OCR applies,
    /// while a reopen failed or lags behind `shared.lease()`, and when newer bytes arrive while
    /// an export file picker is open.
    #[gpui::test]
    fn never_prints_or_exports_older_bytes_than_the_reader_sees(cx: &mut gpui::TestAppContext) {
        use crate::ocr::session::Status as OcrStatus;
        use crate::store::directory::{DocumentDirectory, Init, Name, Source as DirSource};
        use std::sync::Arc;

        let base = crate::store::testing::scratch("never-export-older");
        let book = base.join("Book.pdf");
        fs::write(&book, b"%PDF-1.4\n% v1\n").unwrap();
        let (shared, viewer, view) = open_store_viewer(&base, book, cx);

        // 1. Refused while OCR is applying its committed result.
        view.update(|_, cx| {
            shared.update(cx, |doc, _| doc.ocr.status = OcrStatus::Applying);
            assert!(viewer.read(cx).output_source_for_test(cx).is_none());
            shared.update(cx, |doc, _| doc.ocr.status = OcrStatus::Idle);
            assert!(viewer.read(cx).output_source_for_test(cx).is_some());
        });

        // 2. Refused if shared holds a working lease different from the viewer's own lease,
        // even if generation matches (never join old view.grant with new shared.lease).
        let extra_store = crate::store::Store::open(&base.join("extra-store")).unwrap();
        let extra_dir = DocumentDirectory::create(
            &extra_store,
            Name::File("Book.pdf"),
            None,
            Init::Source {
                source: DirSource::Bytes(b"%PDF-1.4\n% newer\n"),
                imported: false,
                open_only: false,
                destination: None,
            },
        )
        .unwrap();
        let newer_lease = Arc::new(extra_dir.lease_current().unwrap());
        view.update(|_, cx| {
            shared.update(cx, |doc, _| {
                doc.set_working_for_test(Some(newer_lease.clone()))
            });
            assert!(viewer.read(cx).output_source_for_test(cx).is_none());
            shared.update(cx, |doc, _| doc.set_working_for_test(None));
            assert!(viewer.read(cx).output_source_for_test(cx).is_some());
        });

        // 3. Refused if the document advances generation while choose_output or export_docx_pages
        // waits on the file picker.
        for (name, format) in [
            ("stale.docx", None),
            ("stale.png", Some(output::Format::Png)),
        ] {
            let out_path = base.join(name);
            view.update(|window, cx| {
                viewer.update(cx, |viewer, cx| {
                    let generation = viewer.shown_generation();
                    match format {
                        None => viewer.export_docx_pages(vec![1], generation, cx),
                        Some(format) => {
                            let request = output::Export {
                                format,
                                pages: vec![1],
                                conversion: Default::default(),
                                bookmarks: false,
                            };
                            viewer.choose_output(request, generation, window, cx);
                        }
                    }
                });
                // Simulate newer bytes landing while the picker is open.
                shared.update(cx, |doc, _| doc.generation += 1);
            });
            view.simulate_new_path_selection(|_| Some(out_path.clone()));
            view.run_until_parked();
            view.update(|_, cx| {
                let viewer = viewer.read(cx);
                assert!(!viewer.exporting(), "{name}: stale picker must not start");
            });
            assert!(!out_path.exists(), "{name}: must write nothing");
            view.update(|_, cx| {
                let generation = shared.read(cx).generation;
                viewer.update(cx, |viewer, _| viewer.finish_reopen_for_test(generation));
            });
        }

        let _ = fs::remove_dir_all(base);
    }
}

#[cfg(test)]
#[gpui::test]
fn print_failure_uses_localized_title_without_engine_prose(cx: &mut gpui::TestAppContext) {
    use crate::shell::{
        catalog::{Strings, language},
        settings::Settings,
    };
    crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
        cx.global_mut::<Settings>().active.strings = Strings::new(language("de"));
        viewer.print_failure(crate::engine::Error::new("portal", "PRINT_SENTINEL"), cx);
        let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
        let s = &cx.global::<Settings>().active.strings;
        assert_eq!(toast.title.as_ref(), s.text("print.failed"));
        assert_ne!(
            toast.title.as_ref(),
            Strings::new(language("en")).text("print.failed")
        );
        assert!(toast.details.is_none());
        assert!(!toast.title.contains("PRINT_SENTINEL"));

        viewer.print_failure(
            crate::engine::Error::new("no-service", "PRINT_SENTINEL"),
            cx,
        );
        let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
        let s = &cx.global::<Settings>().active.strings;
        assert_eq!(toast.title.as_ref(), s.text("print.noService"));
    });
}

#[cfg(test)]
#[gpui::test]
fn stale_print_warning_expiry_does_not_clear_newer_warning(cx: &mut gpui::TestAppContext) {
    let (dir, view, visual) = crate::viewport::tab::tests::editable_tab("print-warning-seq", cx);
    let first = visual.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.export.print_warning = Some((
                next_export_outcome_seq(),
                "First warning".into(),
                "Page 1".into(),
            ));
            viewer.print_warning_toast("t", &cx.entity()).unwrap()
        })
    });
    let second = visual.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.export.print_warning = Some((
                next_export_outcome_seq(),
                "Second warning".into(),
                "Page 2".into(),
            ));
            viewer.print_warning_toast("t", &cx.entity()).unwrap()
        })
    });
    assert_ne!(
        first.revision, second.revision,
        "each print warning must carry its own revision"
    );

    visual.update(|window, cx| {
        (first.on_expire.expect("on_expire"))(cx);
        (first.on_dismiss.expect("on_dismiss"))(window, cx);
    });
    visual.read(|cx| {
        let kept = view
            .read(cx)
            .print_warning_toast("t", &view)
            .expect("stale print warning expiry/dismiss must not clear newer warning");
        assert_eq!(kept.revision, second.revision);
        assert_eq!(kept.title.as_ref(), "Second warning");
    });

    visual.update(|_, cx| {
        (second.on_expire.expect("on_expire"))(cx);
    });
    visual.read(|cx| {
        assert!(view.read(cx).print_warning_toast("t", &view).is_none());
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn lost_text_is_named_by_page_in_every_language() {
    use crate::shell::catalog::language;
    let english = Strings::new(language("en"));
    assert_eq!(
        text_lost_message(&[12, 40, 41], &english),
        "Text was not kept on 3 pages: \u{2068}12, 40–41\u{2069}."
    );
    assert_eq!(
        text_lost_message(&[7], &english),
        "Text was not kept on 1 page: \u{2068}7\u{2069}."
    );
    let file = |name: &str, pages: &[u32]| FileLoss {
        file: name.into(),
        lost: Lost::Text(pages.to_vec()),
    };
    assert_eq!(
        losses_in_files(&[file("a.djvu", &[7]), file("b.djvu", &[1, 2])], &english),
        "a.djvu: Text was not kept on 1 page: \u{2068}7\u{2069}.\nb.djvu: Text was not kept on 2 pages: \u{2068}1–2\u{2069}."
    );
    let files: Vec<_> = (1..=9).map(|i| file(&format!("{i}.djvu"), &[7])).collect();
    assert!(
        losses_in_files(&files, &english)
            .contains("9.djvu: Text was not kept on 1 page: \u{2068}7\u{2069}.")
    );
    let many: Vec<u32> = (1..=25).map(|n| 2 * n).collect();
    assert!(text_lost_message(&many, &english).ends_with("38, 40\u{2069} and 5 more."));
    for locale in ["de", "es", "fr", "it", "nl", "pt", "pt-BR", "ru"] {
        let message = text_lost_message(&[12, 40, 41], &Strings::new(language(locale)));
        assert!(message.contains("12, 40–41"), "{locale}: {message}");
        assert!(!message.contains(['{', '}']), "{locale}: {message}");
        assert!(!message.starts_with("Text was"), "{locale}: {message}");
        let damaged = FileLoss {
            file: "a.pdf".into(),
            lost: Lost::Attachments,
        };
        let message = losses_in_files(&[damaged], &Strings::new(language(locale)));
        assert!(message.starts_with("a.pdf: "), "{locale}: {message}");
        assert!(
            !message.contains("could not be kept"),
            "{locale}: {message}"
        );
    }
}

#[cfg(test)]
#[gpui::test]
fn long_export_gives_one_sign_unless_cancelled(cx: &mut gpui::TestAppContext) {
    use crate::store::{Store, drill::testing as drill};
    use crate::workspace::{attention::Event, attention::testing as att, session};
    use std::time::Duration;
    let (root, h, mut view) = session::tests::window_of("exp-sign", &["book.pdf"], cx);
    let v = h
        .update(&mut view, |w, _, _| w.active_viewer().unwrap().clone())
        .unwrap();
    view.update(|_, cx| {
        cx.global_mut::<session::Session>().store = Some(Store::open(&root.join("s")).unwrap());
        att::record(cx);
        att::set_long_job(Duration::ZERO, cx);
    });
    view.deactivate_window();
    let sign = vec![Event::RequestAttention(Some(h.window_id()))];
    for (cancel, want) in [(false, sign), (true, vec![])] {
        let held = std::sync::Arc::new(std::sync::Mutex::new(None));
        if cancel {
            let (slot, target) = (held.clone(), root.join("book.pdf"));
            drill::on("export:chosen", move || {
                let mut g = files::testing::Guard::new(2, Duration::from_secs(3600));
                g.hold(target.clone());
                *slot.lock().unwrap() = Some(g);
                Ok(())
            });
        }
        let req = output::Export {
            format: output::Format::Png,
            pages: vec![1],
            conversion: Default::default(),
            bookmarks: false,
        };
        v.update_in(&mut view, |v, w, cx| {
            v.choose_output(req, v.shown_generation(), w, cx)
        });
        let dest = root.join(format!("out-{cancel}.png"));
        view.simulate_new_path_selection(move |_| Some(dest.clone()));
        view.run_until_parked();
        drill::clear();
        if cancel {
            v.update(&mut view, |v, cx| v.cancel_export(cx));
            view.run_until_parked();
            drop(held.lock().unwrap().take());
        }
        assert_eq!(view.update(|_, cx| att::take_events(cx)), want);
    }
    let _ = std::fs::remove_dir_all(root);
}
