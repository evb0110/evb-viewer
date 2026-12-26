//! Export from a view. DOCX (A05, `export-docx`, Ctrl+Shift+E): the destination comes from the save
//! dialog, the text from the bytes the view shows with the text review's drafts, and a status line
//! reports pages read with Cancel, then the outcome.
use super::Viewer;
use crate::shell::status::{Message as _, Voice};
use crate::{
    engine::Error,
    jobs::{Stop, eta::Estimate},
    ocr::{registry, session::fill},
    output::{
        self,
        docx::{Outcome, Request},
    },
    pilot_edit::combine::LostText,
    shell::{
        catalog::{Command, Strings},
        commands::Action,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{self, Dialog, DialogButton, TooltipExt as _, tokens},
    workspace::close::{Job, JobKind},
};
use gpui::{
    AnyElement, BoxShadow, ClickEvent, Context, FontWeight, MouseButton, Role, SharedString, Task,
    Window, div, point, prelude::*, px, rgba, svg,
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) mod annotations;

static EXPORT_OUTCOME_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_export_outcome_seq() -> u64 {
    EXPORT_OUTCOME_SEQ.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone)]
pub struct ExportOutcome {
    seq: u64,
    line: String,
    description: Option<String>,
    detail: Option<String>,
    warn: bool,
    persistent: bool,
    retry: Option<Action>,
    /// Output file to reveal in the file manager for this outcome (W44).
    reveal: Option<PathBuf>,
}

impl ExportOutcome {
    fn with_lost_rights(mut self, count: usize, strings: &Strings) -> Self {
        if count == 0 {
            return self;
        }
        let notice = output::lost_rights_notice(count, strings);
        self.description = Some(match self.description {
            Some(description) => format!("{description}\n{notice}"),
            None => notice,
        });
        self.warn = true;
        self.persistent = true;
        self
    }

    pub(super) fn saved_pdf(
        key: &'static str,
        written: output::Written<PathBuf>,
        strings: &Strings,
    ) -> Self {
        let path = written.value;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let title = strings.text(key).to_owned();
        let line = if name.is_empty() {
            title
        } else {
            format!("{title} · {name}")
        };
        Self {
            seq: next_export_outcome_seq(),
            line,
            description: None,
            detail: None,
            warn: false,
            persistent: false,
            retry: None,
            reveal: Some(path),
        }
        .with_lost_rights(written.lost_rights, strings)
    }
}

fn report_detached_lost_rights(count: usize, cx: &mut gpui::App) {
    if count > 0 {
        let notice = output::lost_rights_notice(count, &cx.global::<Settings>().active.strings);
        crate::workspace::session::add_lasting_notice(notice, cx);
    }
}

const DJVU_BANNER_MAX_WIDTH: f32 = 864.0;
const DJVU_BANNER_NARROW_WIDTH: f32 = 340.0;

#[derive(Default)]
pub(super) struct Export {
    running: Option<(Running, u32, u32)>,
    estimate: Estimate,
    /// The outcome line, whether it warns, the dialog Retry reopens, and its reveal path.
    pub(super) outcome: Option<ExportOutcome>,
    /// Outcome of the most recent completed export run, for agent waiters.
    last_result: Option<Result<(), String>>,
    /// Non-blocking print warning toast (omitted annotations / layout warnings, matching Stable).
    print_warning: Option<(String, String)>,
    /// Per-open-document dismiss state for the floating DjVu banner.
    djvu_banner_dismissed: bool,
    /// Last measured narrow-layout state for the floating DjVu banner (`area` width <= threshold).
    _task: Option<Task<()>>,
}

enum Running {
    Docx(Stop),
    /// Copying or saving the listed annotations. The total is zero when no page has to be read.
    Annotations(Stop),
    Engine(Stop, output::Format),
    PreparingPrint(Stop),
    SystemPrint(Option<Stop>),
}

impl Running {
    /// The pages of the present step, and its name when the export has several.
    fn counts(&self, done: u32, total: u32) -> (u32, u32, Option<&'static str>) {
        if !matches!(self, Self::Engine(_, output::Format::MultipageTiff)) {
            return (done, total, None);
        }
        let pages = total / 2;
        if done > pages {
            (done - pages, pages, Some("export.combiningTiff"))
        } else {
            (done, pages, Some("export.renderingTiff"))
        }
    }

    fn stop(&self) {
        match self {
            Self::Docx(stop)
            | Self::Annotations(stop)
            | Self::Engine(stop, _)
            | Self::PreparingPrint(stop)
            | Self::SystemPrint(Some(stop)) => stop.stop(),
            Self::SystemPrint(None) => {}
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

async fn report_progress(
    viewer: gpui::WeakEntity<Viewer>,
    mut cx: impl gpui::AppContext,
    mut rx: futures::channel::mpsc::UnboundedReceiver<(u32, u32)>,
) {
    use futures::StreamExt;
    let _ = viewer.update(&mut cx, |viewer, _| {
        viewer.export.estimate = Default::default()
    });
    while let Some((done, total)) = rx.next().await {
        let _ = viewer.update(&mut cx, |viewer, cx| {
            if let Some((running, d, t)) = &mut viewer.export.running {
                (*d, *t) = (done, total);
                let (done, total, _) = running.counts(done, total);
                viewer.export.estimate.observe(done, total);
                cx.notify();
            }
        });
    }
}

impl Viewer {
    pub(super) fn exporting(&self) -> bool {
        self.export.running.is_some()
    }

    /// The export or print that ends with this view. A print the system has taken over does not.
    pub(super) fn export_job(&self) -> Option<(Job, Option<(u32, u32)>)> {
        let (running, done, total) = self.export.running.as_ref()?;
        let (kind, stop) = match running {
            Running::Docx(stop) | Running::Annotations(stop) | Running::Engine(stop, _) => {
                (JobKind::Export, stop)
            }
            Running::PreparingPrint(stop) | Running::SystemPrint(Some(stop)) => {
                (JobKind::Print, stop)
            }
            Running::SystemPrint(None) => return None,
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

    pub(super) fn exporting_docx(&self) -> bool {
        matches!(self.export.running, Some((Running::Docx(_), ..)))
    }

    pub(super) fn clear_export_result(&mut self) {
        self.export.last_result = None;
    }

    pub(super) fn export_result(&self) -> Option<Result<(), String>> {
        self.export.last_result.clone()
    }

    #[cfg(test)]
    pub(super) fn set_export_result_for_test(&mut self, result: Option<Result<(), String>>) {
        self.export.last_result = result;
    }

    /// Surfaces a completed Extract-to-New-PDF file through the standard saved-file
    /// toast (Success tone, or persistent Warning if access rights were lost) without
    /// touching unrelated editor notices.
    pub(super) fn extracted_pages_saved(
        &mut self,
        written: output::Written<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.export.outcome = Some(ExportOutcome::saved_pdf(
            "pageOps.extractPages",
            written,
            &cx.global::<Settings>().active.strings,
        ));
        self.record(serde_json::json!({"event": "pages-extracted"}));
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
        let directory = source
            .destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_owned();
        let name = docx_name(&source.destination);
        let destination = cx.prompt_for_new_path(&directory, Some(&name));
        self.controls.set_picker(true);
        self.export.outcome = None;
        self.export.last_result = None;
        let request = Request {
            source,
            pages: Some(pages),
            reviewed,
            fallback_rtl,
        };
        self.export._task = Some(cx.spawn(async move |viewer, cx| {
            let choice = destination.await;
            let stop = Stop::default();
            let Ok(Some((path, chosen, strings))) = viewer.update(cx, |viewer, cx| {
                let strings = cx.global::<Settings>().active.strings.clone();
                // The reader approved the file as it is now, not as the worker finds it.
                let choice = choice.map(|choice| {
                    choice.map(|path| path.map(|path| (request.choose(&path, &strings), path)))
                });
                viewer.controls.set_picker(false);
                cx.notify();
                if viewer.shared().is_none_or(|doc| doc.read(cx).key != owner) {
                    return None;
                }
                let (chosen, path) = match choice {
                    Ok(Ok(Some(chosen))) => chosen,
                    Ok(Ok(None)) => return None,
                    _ => {
                        viewer.open_error("errors.ocr.exportDocx", None, cx);
                        return None;
                    }
                };
                viewer.export.running = Some((Running::Docx(stop.clone()), 0, selected_count));
                viewer.export.outcome = None;
                viewer
                    .record(serde_json::json!({"event": "docx-started", "pages": selected_count}));
                Some((path, chosen, strings))
            }) else {
                return;
            };
            #[cfg(test)]
            crate::store::drill::point("export:chosen").unwrap();
            let reveal_target = path.clone();
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let (tx, rx) = futures::channel::mpsc::unbounded();
            let work = cx.background_executor().spawn(async move {
                request.run(chosen?, &stop, &strings, &|done, total| {
                    let _ = tx.unbounded_send((done, total));
                })
            });
            let progress = report_progress(viewer.clone(), cx.clone(), rx);
            let (result, ()) = futures::join!(work, progress);
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.export.running = None;
                if viewer.shared().is_none_or(|doc| doc.read(cx).key != owner) {
                    if let Ok(Outcome::Saved { lost_rights, .. }) = &result {
                        report_detached_lost_rights(*lost_rights, cx);
                    }
                    cx.notify();
                    return;
                }
                viewer.finish_docx_export(result, reveal_target, name, cx);
                cx.notify();
            });
        }));
    }

    fn finish_docx_export(
        &mut self,
        result: Result<Outcome, output::OutputNotice>,
        reveal_target: PathBuf,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let strings = &cx.global::<Settings>().active.strings;
        self.export.last_result = Some(match &result {
            Ok(Outcome::Saved { .. }) => Ok(()),
            Ok(Outcome::NoText) => Err(strings.text("errors.ocr.noText").to_owned()),
            Ok(Outcome::Cancelled) => Err("DOCX export was cancelled.".into()),
            Err(message) => Err(message.receipt_text()),
        });
        let mut description = None;
        let mut detail = None;
        let (event, outcome, lost_rights) = match result {
            Ok(Outcome::Saved {
                unavailable,
                lost_rights,
            }) if unavailable.is_empty() => {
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
                    lost_rights,
                )
            }
            Ok(Outcome::Saved {
                unavailable,
                lost_rights,
            }) => {
                let pages: Vec<String> = unavailable.iter().take(5).map(u32::to_string).collect();
                let more = unavailable.len() > 5;
                let mut listed = pages.join(", ");
                if more {
                    listed.push('…');
                }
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
                    lost_rights,
                )
            }
            Ok(Outcome::NoText) => (
                "no-text",
                Some((strings.text("errors.ocr.noText").to_owned(), true, None)),
                0,
            ),
            Ok(Outcome::Cancelled) => (
                "cancelled",
                Some((
                    format!(
                        "{} · {}",
                        strings.text("toolbar.exportDocx"),
                        strings.text("annotations.replyStatus.cancelled")
                    ),
                    false,
                    None,
                )),
                0,
            ),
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
                    0,
                )
            }
        };
        self.record(serde_json::json!({"event": "docx-finished", "outcome": event}));
        let reveal = matches!(event, "saved" | "partial").then_some(reveal_target);
        self.export.outcome = outcome.map(|(line, warn, retry)| {
            ExportOutcome {
                seq: next_export_outcome_seq(),
                description,
                detail,
                line,
                warn,
                persistent: false,
                retry,
                reveal,
            }
            .with_lost_rights(lost_rights, strings)
        });
    }

    pub(super) fn cancel_export(&mut self, cx: &mut Context<Self>) {
        if let Some((cancel, ..)) = &self.export.running {
            cancel.stop();
            let event = match cancel {
                Running::Docx(_) => "docx-cancel-requested",
                Running::Annotations(_) => "annotations-cancel-requested",
                Running::Engine(..) => "output-cancel-requested",
                Running::PreparingPrint(_) | Running::SystemPrint(Some(_)) => {
                    "print-cancel-requested"
                }
                Running::SystemPrint(None) => return,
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
        self.export.outcome = Some(ExportOutcome {
            seq: next_export_outcome_seq(),
            description: None,
            detail: None,
            line: line.into(),
            warn: false,
            persistent: false,
            retry: None,
            reveal: None,
        });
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
            persistent: false,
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
            let label = strings.text(phase.unwrap_or(match active {
                Running::Docx(_) => "toolbar.exportDocx",
                Running::Annotations(_) => "annotations.annotations",
                Running::Engine(_, format) => format.status(),
                Running::PreparingPrint(_) => "print.preparing",
                Running::SystemPrint(_) => "print.waitingForSystem",
            }));
            let line = if matches!(active, Running::SystemPrint(_)) || total == 0 {
                label.to_owned()
            } else {
                let estimate = &self.export.estimate;
                estimate.after(format!("{label} · {done}/{total}"), strings)
            };
            let mut item = ToastItem::new(format!("export-{tab_id}"), ToastTone::Info, line)
                .lifetime(ToastLifetime::Persistent)
                .dismissible(false);
            if !matches!(active, Running::SystemPrint(None)) {
                let cancel_label = strings
                    .text(if matches!(active, Running::Docx(_)) {
                        "toolbar.cancelDocxExport"
                    } else {
                        "common.cancel"
                    })
                    .to_owned();
                let cancel_viewer = weak;
                item = item.action(ToastAction::new(
                    "docx-status-action",
                    cancel_label,
                    move |_, cx| {
                        let _ = cancel_viewer.update(cx, |viewer, cx| viewer.cancel_export(cx));
                    },
                ));
            }
            return Some(item);
        }

        let ExportOutcome {
            seq,
            description,
            detail,
            line,
            warn,
            persistent,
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
            .lifetime(if *persistent {
                ToastLifetime::Persistent
            } else if reveal.is_some() {
                ToastLifetime::SavedFile
            } else {
                ToastLifetime::Default
            });
            if let Some(description) = description {
                item = item.description(description.clone());
            }
            item
        };
        if description.is_some() && !*warn {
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
            // A converted DjVu is already open here.
            if path.extension().is_none_or(|extension| extension != "pdf") {
                let open_path = path.clone();
                item = item.action(
                    ToastAction::new(
                        "export-open",
                        strings.text("textReview.open").to_owned(),
                        move |_, cx| {
                            let _ = crate::shell::reveal::open_saved_file(&open_path, cx);
                        },
                    )
                    .soft()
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
        let (title, description) = self.export.print_warning.as_ref()?;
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
            .on_dismiss(move |_, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| {
                    viewer.export.print_warning = None;
                    cx.notify();
                });
            })
            .on_expire(move |cx| {
                let _ = expire_viewer.update(cx, |viewer, cx| {
                    viewer.export.print_warning = None;
                    cx.notify();
                });
            }),
        )
    }
}

/// Names the pages of a converted DjVu that lost their text. A long list ends in a number.
fn text_lost_message(pages: &[u32], strings: &Strings) -> String {
    const NAMED: usize = 20;
    let mut listed = pages
        .iter()
        .take(NAMED)
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if pages.len() > NAMED {
        listed = fill(
            strings.text("scanCleanup.sourceTextOmittedMorePages"),
            &[
                ("pages", listed),
                ("remaining", (pages.len() - NAMED).to_string()),
            ],
        );
    }
    fill(
        &strings.count("djvu.textLostPages", pages.len()),
        &[("pages", listed)],
    )
}

/// The same for documents made of several files: one line for each file that lost text.
pub(crate) fn text_lost_in_files(lost: &[LostText], strings: &Strings) -> String {
    const NAMED: usize = 5;
    let mut lines: Vec<String> = lost
        .iter()
        .take(NAMED)
        .map(|lost| format!("{}: {}", lost.file, text_lost_message(&lost.pages, strings)))
        .collect();
    if lost.len() > NAMED {
        lines.push("…".into());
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
        let mut pages: Vec<u32> = prepared.warnings.iter().map(|w| w.page).collect();
        pages.sort_unstable();
        pages.dedup();
        let list: Vec<String> = pages.iter().map(u32::to_string).collect();
        let page_label = strings
            .text("print.fileNamePages")
            .replace("{pages}", &list.join(", "));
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
        matches!(
            self.export.running,
            Some((Running::Engine(_, output::Format::Pdf), ..))
        )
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
        let scale = active.scale();
        let palette = crate::ui::contrast::palette(active.dark);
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
        let action_label = active.strings.text("djvu.convertToPdf").to_owned();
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
                div()
                    .id("djvu-banner-convert")
                    .debug_selector(|| "djvu-banner-convert".into())
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .flex_none()
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .px(px(tokens::SPACE_3XL * scale))
                    .h(px(tokens::CONTROL_HEIGHT_XS * scale))
                    .flex()
                    .items_center()
                    .bg(theme.primary.opacity(0.10))
                    .text_size(px(tokens::FONT_SIZE_XS * scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.primary)
                    .whitespace_nowrap()
                    .hover(move |s| s.bg(theme.primary.opacity(0.15)))
                    .aria_label(SharedString::from(action_label.clone()))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.open_output(crate::shell::commands::Action::ConvertDjvu, window, cx);
                    }))
                    .child(action_label),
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
                    .hover_bg(theme.hover)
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

    /// The one progress display of a DjVu conversion, over its own view
    /// (Stable `DjvuConversionOverlay`). Its keys are the viewer's: Escape,
    /// Enter and Space cancel.
    pub(super) fn conversion_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Some((Running::Engine(_, output::Format::Pdf), done, total)) = &self.export.running
        else {
            return None;
        };
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let title = active.strings.text("djvu.overlayConverting").to_owned();
        let cancel = active.strings.text("common.cancel").to_owned();
        let estimate = &self.export.estimate;
        let count = estimate.after(format!("{done}/{total}"), &active.strings);
        let fill = ((*done as f32) / ((*total).max(1) as f32)).clamp(0.0, 1.0);
        let viewer = cx.entity().downgrade();
        Some(
            Dialog::new(&self.focus, title)
                .width(440.)
                .keyboard(false)
                .button(DialogButton::secondary(cancel, move |_, cx| {
                    let _ = viewer.update(cx, |viewer, cx| viewer.cancel_export(cx));
                }))
                .child(
                    div()
                        .w_full()
                        .h(px(6. * scale))
                        .flex_none()
                        .rounded_full()
                        .bg(theme.border)
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(fill))
                                .rounded_full()
                                .bg(theme.primary),
                        ),
                )
                .child(div().text_color(theme.muted).child(count))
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
    fn text_source(&self, cx: &gpui::App) -> Option<output::Source> {
        let view = self.document.as_ref()?;
        let shared = self.shared()?.read(cx);
        if shared.saving
            || shared.paging
            || shared.correcting
            || shared.view_path() != view.grant.path
        {
            return None;
        }
        let components = match &view.source {
            super::Source::Pdf(_) => None,
            super::Source::Djvu(djvu) => Some(djvu.components.clone()),
        };
        Some(output::Source {
            grant: view.grant.clone(),
            destination: shared.destination(),
            lease: shared.lease(),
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
        if !self.targets_current(generation, cx) {
            return;
        }
        let Some(source) = self.output_source(cx) else {
            self.open_error("errors.export.writeFailed", None, cx);
            return;
        };
        let folder = source.destination.parent().unwrap_or(Path::new("."));
        let stem = source
            .destination
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let suffix = request.format.suffix();
        let name = crate::store::publication::name_with_suffix(&format!("{stem}.{suffix}"), "")
            .unwrap_or_else(|_| format!("document.{suffix}"));
        let previous = window.focused(cx);
        let response = cx.prompt_for_new_path(folder, Some(&name));
        self.controls.set_picker(true);
        self.export.outcome = None;
        self.export.last_result = None;
        self.export._task = Some(cx.spawn_in(window, async move |viewer, cx| {
            let response = response.await;
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                let strings = &cx.global::<Settings>().active.strings;
                // The reader approved the file as it is now, not as the worker finds it.
                let response = response.map(|choice| {
                    choice.map(|path| path.map(|path| request.choose(&source, &path, strings)))
                });
                viewer.controls.set_picker(false);
                cx.notify();
                match response {
                    Ok(Ok(Some(chosen)))
                        if viewer
                            .shared()
                            .is_some_and(|s| s.read(cx).key == source.owner) =>
                    {
                        // The conversion dialog takes the keys, unless the
                        // reader has moved elsewhere while choosing.
                        if request.format == output::Format::Pdf && window.focused(cx) == previous {
                            window.focus(&viewer.focus, cx);
                        }
                        viewer.run_output(source, request, chosen, cx);
                    }
                    Ok(Ok(_)) => {}
                    _ => viewer.open_error("errors.export.writeFailed", None, cx),
                }
            });
        }));
    }

    fn run_output(
        &mut self,
        source: output::Source,
        request: output::Export,
        chosen: Result<output::Chosen, output::OutputNotice>,
        cx: &mut Context<Self>,
    ) {
        let strings = cx.global::<Settings>().active.strings.clone();
        let stop = Stop::default();
        let count = request.pages.len() as u32;
        let pages = request.pages.clone();
        let format = request.format;
        let readers = cx
            .global::<crate::workspace::session::Session>()
            .readers
            .clone();
        let owner = source.owner;
        let progress_total = if format == output::Format::MultipageTiff {
            count * 2
        } else {
            count
        };
        self.export.running = Some((Running::Engine(stop.clone(), format), 0, progress_total));
        self.record(
            serde_json::json!({"event":"output-started","pages":count,"format":format.suffix()}),
        );
        self.export._task = Some(cx.spawn(async move |viewer, cx| {
            #[cfg(test)]
            crate::store::drill::point("export:chosen").unwrap();
            let (tx, rx) = futures::channel::mpsc::unbounded();
            let work = cx.background_executor().spawn(async move {
                let result = match chosen {
                    Ok(chosen) => {
                        request.run(&source, chosen, &stop, &strings, &mut |done, total| {
                            let _ = tx.unbounded_send((done, total));
                        })
                    }
                    Err(notice) => output::Outcome::Warning(notice),
                };
                drop(tx);
                let opened = match &result {
                    output::Outcome::Saved { paths, .. } if format == output::Format::Pdf => Some(
                        super::Opened::open(paths[0].clone(), None, readers, None)
                            .map_err(|_| paths[0].clone()),
                    ),
                    _ => None,
                };
                (result, opened)
            });
            let progress = report_progress(viewer.clone(), cx.clone(), rx);
            let ((result, opened), ()) = futures::join!(work, progress);
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.export.running = None;
                if viewer.shared().is_none_or(|doc| doc.read(cx).key != owner) {
                    if let output::Outcome::Saved { lost_rights, .. } = &result {
                        report_detached_lost_rights(*lost_rights, cx);
                    }
                    cx.notify();
                    return;
                }
                if let Some(opened) = opened {
                    match opened {
                        Ok(pdf) => viewer.open_converted(pdf, &pages, cx),
                        Err(path) => viewer.open_error("errors.file.open", Some(path), cx),
                    }
                }
                viewer.finish_output(format, count, result, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn finish_output(
        &mut self,
        format: output::Format,
        count: u32,
        result: output::Outcome,
        cx: &mut Context<Self>,
    ) {
        let strings = &cx.global::<Settings>().active.strings;
        self.export.last_result = Some(match &result {
            output::Outcome::Saved { .. } => Ok(()),
            output::Outcome::Warning(message) => Err(message.receipt_text()),
            output::Outcome::Cancelled => Err("The export was cancelled.".into()),
        });
        let mut detail = None;
        let (outcome, notice, reveal, lost_rights) = match result {
            output::Outcome::Saved {
                paths,
                text_lost,
                dpi_clamped,
                lost_rights,
            } => {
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
                if !text_lost.is_empty() {
                    summary.push_str(" · ");
                    summary.push_str(&text_lost_message(&text_lost, strings));
                }
                if let Some((requested, used, page_count)) = dpi_clamped {
                    summary.push_str(" · ");
                    summary.push_str(&fill(
                        strings.text("export.loweredDpi"),
                        &[
                            ("count", page_count.to_string()),
                            ("requested", requested.to_string()),
                            ("used", used.to_string()),
                        ],
                    ));
                }
                let split = format == output::Format::MultipageTiff && paths.len() > 1;
                if split {
                    summary.push_str(" · ");
                    summary.push_str(&fill(
                        strings.text("export.tiffSplit"),
                        &[("count", paths.len().to_string())],
                    ));
                }
                let warn = !text_lost.is_empty() || dpi_clamped.is_some() || split;
                if warn {
                    crate::app_log::warn(&format!("export finished: {summary}"));
                }
                ("saved", Some((summary, warn, None)), first, lost_rights)
            }
            output::Outcome::Warning(message) => {
                crate::app_log::error(&format!("export failed: {}", message.diagnostic_text()));
                detail = message.detail;
                let retry = match format {
                    output::Format::Pdf => Action::ConvertDjvu,
                    output::Format::MultipageTiff => Action::ExportTiff,
                    _ => Action::ExportImages,
                };
                ("failed", Some((message.line, true, Some(retry))), None, 0)
            }
            output::Outcome::Cancelled => ("cancelled", None, None, 0),
        };
        self.export.outcome = notice.map(|(line, warn, retry)| {
            ExportOutcome {
                seq: next_export_outcome_seq(),
                description: (reveal.is_some() && format != output::Format::Pdf)
                    .then(|| strings.count("export.pageCount", count as usize)),
                detail,
                line,
                warn,
                persistent: false,
                retry,
                reveal,
            }
            .with_lost_rights(lost_rights, strings)
        });
        self.record(serde_json::json!({"event":"output-finished","outcome":outcome}));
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
        if !self.targets_current(generation, cx) {
            return;
        }
        let Some(source) = self.output_source(cx) else {
            self.open_error("print.failed", None, cx);
            return;
        };
        let owner = source.owner;
        let count = pages.len() as u32;
        let stop = Stop::default();
        self.export.outcome = None;
        self.export.print_warning = None;
        self.export.running = Some((Running::PreparingPrint(stop.clone()), 0, count));
        self.record(serde_json::json!({"event":"print-started","pages":pages}));
        self.export._task = Some(cx.spawn_in(window, async move |viewer, cx| {
            let (tx, rx) = futures::channel::mpsc::unbounded();
            let cancel = stop.clone();
            let executor = cx.background_executor().clone();
            let work = executor.clone().spawn(async move {
                let prepared = print.prepare(&source, pages, &cancel, &mut |done, total| {
                    let _ = tx.unbounded_send((done, total));
                })?;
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
                    viewer.print_cancelled(cx);
                    return;
                }
                match result {
                    Ok((prepared, queues)) => {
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
                    Err(error) => viewer.print_failure(error, cx),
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
            self.export.print_warning = Some(print_warning_copy(&prepared, cx));
            cx.notify();
        }
        Some(prepared)
    }

    // Windows draws each sheet itself and can still cancel between sheets.
    // Other platforms hand cancellation to the native print system.
    pub(super) fn deliver_print(
        &mut self,
        prepared: output::Prepared,
        printer: Option<String>,
        _window: &Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(any(target_os = "linux", windows))]
        let parent = crate::print::dialog_parent(_window);
        #[cfg(windows)]
        let stop = Stop::default();
        #[cfg(windows)]
        let running = Running::SystemPrint(Some(stop.clone()));
        #[cfg(not(windows))]
        let running = Running::SystemPrint(None);
        self.export.running = Some((running, 0, prepared.sheets));
        self.export._task = Some(cx.spawn(async move |viewer, cx| {
            let result = cx.background_executor().spawn(async move {
                prepared.deliver(printer, #[cfg(windows)] stop, #[cfg(any(target_os="linux", windows))] parent)
            }).await;
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.export.running = None;
                match result {
                    Ok(report) => {
                        let unconfirmed = report["confirmed"] == false;
                        let key = if unconfirmed { "print.unconfirmed" } else { "print.submitted" };
                        viewer.record(serde_json::json!({"event":"print-finished","route":report["route"],"outcome":if unconfirmed {"unconfirmed"} else {"submitted"}}));
                        viewer.export.outcome = Some(ExportOutcome {
                            seq: next_export_outcome_seq(),
                            description: None,
                            detail: None,
                            line: cx.global::<Settings>().active.strings.text(key).to_owned(),
                            warn: unconfirmed,
                            persistent: false,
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
        self.export.outcome = Some(ExportOutcome {
            seq: next_export_outcome_seq(),
            description: None,
            detail: None,
            line: cx
                .global::<Settings>()
                .active
                .strings
                .text("print.cancelled")
                .to_owned(),
            warn: false,
            persistent: false,
            retry: None,
            reveal: None,
        });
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
            "denied" => strings.text("print.denied").to_owned(),
            _ => strings.text("print.failed").to_owned(),
        };
        self.export.outcome = Some(ExportOutcome {
            seq: next_export_outcome_seq(),
            description: None,
            detail: Some(detail),
            line: message,
            warn: true,
            persistent: false,
            retry: None,
            reveal: None,
        });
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
                persistent: false,
                retry: None,
                reveal: Some(std::env::temp_dir().join("book.tiff")),
            });
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            assert_eq!(toast.tone, ToastTone::Warning);
            assert!(toast.actions.iter().any(|a| a.id.as_ref() == "export-open"));
        });
    }

    #[gpui::test]
    fn extracted_pages_saved_with_lost_rights_warns_once_without_wiping_editor(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("extracted.pdf");
            let expected = cx
                .global::<Settings>()
                .active
                .strings
                .text("errors.export.lostRights")
                .to_owned();
            let save_text = cx
                .global::<Settings>()
                .active
                .strings
                .text("errors.save.savedLostRights")
                .to_owned();

            // An unrelated Save warning on the tab must survive both lost-rights and normal extracts.
            viewer.editor.feedback_key("errors.save.savedOtherKept");
            viewer.finish_extract_pages(
                Ok(output::Written {
                    value: path.clone(),
                    lost_rights: 1,
                }),
                None,
                cx,
            );
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("errors.save.savedOtherKept")
            );
            let toast = viewer.export_toast("tab-1", &cx.entity(), cx).unwrap();
            assert_eq!(toast.tone, ToastTone::Warning);
            assert_eq!(toast.lifetime, crate::ui::ToastLifetime::Persistent);
            assert!(toast.show_status_icon);
            assert!(toast.title.contains("extracted.pdf"), "{}", toast.title);
            assert_eq!(toast.description.as_deref(), Some(expected.as_str()));
            assert_ne!(toast.description.as_deref(), Some(save_text.as_str()));
            assert!(
                toast
                    .actions
                    .iter()
                    .any(|a| a.id.as_ref() == "export-reveal-in-folder")
            );

            viewer.finish_extract_pages(
                Ok(output::Written {
                    value: path,
                    lost_rights: 0,
                }),
                None,
                cx,
            );
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("errors.save.savedOtherKept")
            );
            let toast = viewer.export_toast("tab-1", &cx.entity(), cx).unwrap();
            assert_eq!(toast.tone, ToastTone::Success);
            assert_eq!(toast.lifetime, crate::ui::ToastLifetime::SavedFile);
            assert!(toast.description.is_none());
        });
    }

    #[gpui::test]
    fn export_with_lost_rights_warns_once_without_clobbering_result_or_editor(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            let dir = tempfile::tempdir().unwrap();
            let strings = cx.global::<Settings>().active.strings.clone();
            let one_notice = strings.text("errors.export.lostRights");
            let two_notice = output::lost_rights_notice(2, &strings);
            viewer.editor.feedback_key("errors.save.savedOtherKept");

            // Multi-file image export with 2 files losing rights keeps page count and warns once with "2".
            viewer.finish_output(
                output::Format::Png,
                2,
                output::Outcome::Saved {
                    paths: vec![dir.path().join("p-001.png"), dir.path().join("p-002.png")],
                    text_lost: Vec::new(),
                    dpi_clamped: None,
                    lost_rights: 2,
                },
                cx,
            );
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            assert_eq!(toast.tone, ToastTone::Warning);
            assert_eq!(toast.lifetime, crate::ui::ToastLifetime::Persistent);
            assert!(toast.show_status_icon);
            let desc = toast.description.as_deref().unwrap();
            assert!(
                desc.contains(&strings.count("export.pageCount", 2)),
                "{desc}"
            );
            assert_eq!(desc.matches(two_notice.as_str()).count(), 1, "{desc}");
            assert!(toast.actions.iter().any(|a| a.id.as_ref() == "export-open"));
            assert!(
                toast
                    .actions
                    .iter()
                    .any(|a| a.id.as_ref() == "export-reveal-in-folder")
            );
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("errors.save.savedOtherKept")
            );

            // DjVu-to-PDF conversion keeps text-lost warning and shows lost rights once.
            viewer.finish_output(
                output::Format::Pdf,
                1,
                output::Outcome::Saved {
                    paths: vec![dir.path().join("converted.pdf")],
                    text_lost: vec![1],
                    dpi_clamped: None,
                    lost_rights: 1,
                },
                cx,
            );
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            assert_eq!(toast.tone, ToastTone::Warning);
            assert_eq!(toast.lifetime, crate::ui::ToastLifetime::Persistent);
            assert!(toast.title.contains("converted.pdf"), "{}", toast.title);
            assert_eq!(toast.description.as_deref(), Some(one_notice));
        });
    }

    #[gpui::test]
    fn docx_with_lost_rights_warns_once_for_full_and_partial_output(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            let dir = tempfile::tempdir().unwrap();
            let strings = cx.global::<Settings>().active.strings.clone();
            let one_notice = strings.text("errors.export.lostRights");
            viewer.editor.feedback_key("errors.save.savedOtherKept");
            // Full DOCX keeps "Saved to out.docx" and appends the export lost-rights sentence.
            let docx = dir.path().join("out.docx");
            viewer.finish_docx_export(
                Ok(Outcome::Saved {
                    unavailable: Vec::new(),
                    lost_rights: 1,
                }),
                docx.clone(),
                "out.docx".into(),
                cx,
            );
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            assert_eq!(toast.tone, ToastTone::Warning);
            assert_eq!(toast.lifetime, crate::ui::ToastLifetime::Persistent);
            let desc = toast.description.as_deref().unwrap();
            assert!(desc.contains("out.docx"), "{desc}");
            assert!(desc.matches(one_notice).count() == 1, "{desc}");

            // Partial DOCX keeps the missing-pages notice and shows lost rights once.
            viewer.finish_docx_export(
                Ok(Outcome::Saved {
                    unavailable: vec![2],
                    lost_rights: 1,
                }),
                docx,
                "out.docx".into(),
                cx,
            );
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            assert_eq!(toast.tone, ToastTone::Warning);
            assert_eq!(toast.lifetime, crate::ui::ToastLifetime::Persistent);
            assert!(toast.title.contains("out.docx"), "{}", toast.title);
            assert!(toast.title.contains('2'), "{}", toast.title);
            assert_eq!(toast.description.as_deref(), Some(one_notice));
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("errors.save.savedOtherKept")
            );
        });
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
                persistent: false,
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
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, _| {
            viewer.export.running = Some((Running::SystemPrint(None), 0, 21));
            assert!(viewer.export_job().is_none());
            viewer.export.running = Some((Running::PreparingPrint(Stop::default()), 3, 21));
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
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.export.outcome = Some(ExportOutcome {
                    seq: next_export_outcome_seq(),
                    description: None,
                    detail: None,
                    line: "Exported".into(),
                    warn: false,
                    persistent: false,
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

                // Print is later cancelled without dismissing the earlier export toast.
                viewer.print_cancelled(cx);
                let second = viewer
                    .export_toast("tab-1", &cx.entity(), cx)
                    .expect("cancelled print toast");
                assert!(
                    !second
                        .actions
                        .iter()
                        .any(|a| a.id.as_ref() == "export-reveal-in-folder"
                            || a.id.as_ref() == "export-open"),
                    "later print result must not offer file actions for an older exported file"
                );
            });
        });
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

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let (djvu, pages) = make_djvu_source();
                let doc = viewer.document.as_mut().unwrap();
                doc.source = crate::viewport::Source::Djvu(djvu);
                doc.pages = pages;
                doc.pages_generation += 1;
                cx.notify();
            });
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
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scroll.top = 120.;
                cx.notify();
            })
        });
        cx.run_until_parked();
        let before = (placed(cx), cx.update(|_, cx| view.read(cx).scroll));
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.export.running =
                    Some((Running::Engine(stop.clone(), output::Format::Pdf), 1, 3));
                cx.notify();
            })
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
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.export.running = None;
                cx.notify();
            })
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
        cx.update(|_, cx| {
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
            })
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_converted_pdf_opens_at_the_same_page_and_zoom(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("converted-view", cx);
        let path = dir.join("converted.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.zoom = super::super::Zoom::Manual(2.);
                viewer.jump(3);
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let pages = vec![crate::viewport::tab::tests::PAGE; 3];
                let pdf = crate::viewport::reader::Readers::default()
                    .inert_pdf_pages(path.clone(), pages);
                // Source pages 2 to 4 were converted: page 3 is the second.
                viewer.open_converted(pdf, &[2, 3, 4], cx);
            })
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
}

#[cfg(test)]
#[gpui::test]
fn print_failure_uses_localized_title_and_keeps_technical_reason(cx: &mut gpui::TestAppContext) {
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
        assert!(
            toast
                .details
                .as_ref()
                .is_some_and(|d| d.contains("PRINT_SENTINEL"))
        );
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

#[test]
fn lost_text_is_named_by_page_in_every_language() {
    use crate::shell::catalog::language;
    let english = Strings::new(language("en"));
    assert_eq!(
        text_lost_message(&[12, 40, 41], &english),
        "Text was not kept on 3 pages: 12, 40, 41."
    );
    assert_eq!(
        text_lost_message(&[7], &english),
        "Text was not kept on 1 page: 7."
    );
    let file = |name: &str, pages: &[u32]| LostText {
        file: name.into(),
        pages: pages.to_vec(),
    };
    assert_eq!(
        text_lost_in_files(&[file("a.djvu", &[7]), file("b.djvu", &[1, 2])], &english),
        "a.djvu: Text was not kept on 1 page: 7.\nb.djvu: Text was not kept on 2 pages: 1, 2."
    );
    let files = vec![file("a.djvu", &[7]); 9];
    assert_eq!(text_lost_in_files(&files, &english).lines().count(), 6);
    let many: Vec<u32> = (1..=25).collect();
    assert!(text_lost_message(&many, &english).ends_with("19, 20 and 5 more."));
    for locale in ["de", "es", "fr", "it", "nl", "pt", "pt-BR", "ru"] {
        let message = text_lost_message(&[12, 40, 41], &Strings::new(language(locale)));
        assert!(message.contains("12, 40, 41"), "{locale}: {message}");
        assert!(!message.contains(['{', '}']), "{locale}: {message}");
        assert!(!message.starts_with("Text was"), "{locale}: {message}");
    }
}
