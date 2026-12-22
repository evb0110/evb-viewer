//! Export from a view. DOCX (A05, `export-docx`, Ctrl+Shift+E): the destination comes from the save
//! dialog, the text from the bytes the view shows with the text review's drafts, and a status line
//! reports pages read with Cancel, then the outcome.
use super::Viewer;
use crate::{
    engine::Error,
    jobs::Stop,
    ocr::{registry, session::fill},
    output::{
        self,
        docx::{Outcome, Request},
    },
    shell::{
        catalog::Command,
        commands::Action,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{Dialog, DialogButton},
};
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, Role, SharedString, Task, Window, div,
    prelude::*, px,
};
use std::path::{Path, PathBuf};

struct ExportOutcome {
    line: String,
    warn: bool,
    retry: Option<Action>,
    /// Output file to reveal in the file manager for this outcome (W44).
    reveal: Option<PathBuf>,
}

#[derive(Default)]
pub(super) struct Export {
    running: Option<(Running, u32, u32)>,
    /// The outcome line, whether it warns, the dialog Retry reopens, and its reveal path.
    outcome: Option<ExportOutcome>,
    /// Outcome of the most recent completed export run, for agent waiters.
    last_result: Option<Result<(), String>>,
    /// Non-blocking print warning toast (omitted annotations / layout warnings, matching Stable).
    print_warning: Option<(String, String)>,
    _task: Option<Task<()>>,
}

enum Running {
    Docx(Stop),
    Engine(Stop, output::Format),
    PreparingPrint(Stop),
    SystemPrint(Option<Stop>),
}

impl Running {
    fn stop(&self) {
        match self {
            Self::Docx(stop)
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
    while let Some((done, total)) = rx.next().await {
        let _ = viewer.update(&mut cx, |viewer, cx| {
            if let Some((_, d, t)) = &mut viewer.export.running {
                (*d, *t) = (done, total);
                cx.notify();
            }
        });
    }
}

impl Viewer {
    pub(super) fn exporting(&self) -> bool {
        self.export.running.is_some()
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
    /// success toast (Success tone + Show in folder) rather than the editor error toast.
    pub(super) fn extracted_pages_saved(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let title = cx
            .global::<Settings>()
            .active
            .strings
            .text("pageOps.extractPages")
            .to_owned();
        let line = if name.is_empty() {
            title
        } else {
            format!("{title} · {name}")
        };
        self.editor.feedback_key("");
        self.export.outcome = Some(ExportOutcome {
            line,
            warn: false,
            retry: None,
            reveal: Some(path),
        });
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
        let name = source
            .destination
            .file_stem()
            .map(|stem| format!("{}.docx", stem.to_string_lossy()))
            .unwrap_or_else(|| "document.docx".into());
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
            let Ok(Some((path, strings))) = viewer.update(cx, |viewer, cx| {
                viewer.controls.set_picker(false);
                cx.notify();
                if viewer.shared().is_none_or(|doc| doc.read(cx).key != owner) {
                    return None;
                }
                let path = match choice {
                    Ok(Ok(Some(path))) => path,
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
                Some((path, cx.global::<Settings>().active.strings.clone()))
            }) else {
                return;
            };
            let reveal_target = path.clone();
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let (tx, rx) = futures::channel::mpsc::unbounded();
            let work = cx.background_executor().spawn(async move {
                request.run(&path, &stop, &strings, &|done, total| {
                    let _ = tx.unbounded_send((done, total));
                })
            });
            let progress = report_progress(viewer.clone(), cx.clone(), rx);
            let (result, ()) = futures::join!(work, progress);
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.export.running = None;
                if viewer.shared().is_none_or(|doc| doc.read(cx).key != owner) {
                    cx.notify();
                    return;
                }
                let strings = &cx.global::<Settings>().active.strings;
                viewer.export.last_result = Some(match &result {
                    Ok(Outcome::Saved { .. }) => Ok(()),
                    Ok(Outcome::NoText) => Err(strings.text("errors.ocr.noText").to_owned()),
                    Ok(Outcome::Cancelled) => Err("DOCX export was cancelled.".into()),
                    Err(message) => Err(message.clone()),
                });
                let (event, outcome) = match result {
                    Ok(Outcome::Saved { unavailable }) if unavailable.is_empty() => (
                        "saved",
                        Some((
                            format!(
                                "{} · {}",
                                strings.text("notifications.docxSavedTitle"),
                                fill(
                                    strings.text("notifications.docxSavedDescription"),
                                    &[("name", name)]
                                )
                            ),
                            false,
                            None,
                        )),
                    ),
                    Ok(Outcome::Saved { unavailable }) => {
                        let pages: Vec<String> =
                            unavailable.iter().take(5).map(u32::to_string).collect();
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
                        )
                    }
                    Ok(Outcome::NoText) => (
                        "no-text",
                        Some((strings.text("errors.ocr.noText").to_owned(), true, None)),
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
                    ),
                    Err(message) => (
                        "failed",
                        Some((message, true, Some(Action::Reader(Command::ExportDocx)))),
                    ),
                };
                viewer.record(serde_json::json!({"event": "docx-finished", "outcome": event}));
                let reveal = matches!(event, "saved" | "partial").then_some(reveal_target);
                viewer.export.outcome = outcome.map(|(line, warn, retry)| ExportOutcome {
                    line,
                    warn,
                    retry,
                    reveal,
                });
                cx.notify();
            });
        }));
    }

    pub(super) fn cancel_export(&mut self, cx: &mut Context<Self>) {
        if let Some((cancel, ..)) = &self.export.running {
            cancel.stop();
            let event = match cancel {
                Running::Docx(_) => "docx-cancel-requested",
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
            let label = strings.text(match active {
                Running::Docx(_) => "toolbar.exportDocx",
                Running::Engine(_, format) => format.status(),
                Running::PreparingPrint(_) => "print.preparing",
                Running::SystemPrint(_) => "print.waitingForSystem",
            });
            let line = if matches!(active, Running::SystemPrint(_)) {
                label.to_owned()
            } else {
                format!("{label} · {done}/{total}")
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
            line,
            warn,
            retry,
            reveal,
        } = self.export.outcome.as_ref()?;
        let mut item = ToastItem::new(
            format!("export-{tab_id}"),
            if *warn {
                ToastTone::Error
            } else {
                ToastTone::Success
            },
            line.clone(),
        )
        .lifetime(if *warn {
            ToastLifetime::Failure
        } else if reveal.is_some() {
            ToastLifetime::SavedFile
        } else {
            ToastLifetime::Default
        });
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
                    .primary(),
                );
            }
            let reveal_label = strings.text("status.showInFolder").to_owned();
            item = item.action(ToastAction::new(
                "export-reveal-in-folder",
                reveal_label,
                move |_, cx| {
                    let _ = crate::shell::reveal::reveal_in_folder(&path, cx);
                },
            ));
        }
        let dismiss_viewer = weak;
        item = item.on_dismiss(move |_, cx| {
            let _ = dismiss_viewer.update(cx, |viewer, cx| {
                viewer.export.outcome = None;
                cx.notify();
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
            }),
        )
    }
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

    /// View-only banner shown above DjVu documents with a direct Convert to PDF action (B5).
    pub(super) fn djvu_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let is_djvu = self
            .document
            .as_ref()
            .is_some_and(|doc| matches!(doc.source, super::Source::Djvu(_)));
        if !is_djvu {
            return None;
        }
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let hint = active.strings.text("djvu.bannerHint").to_owned();
        let action_label = active.strings.text("djvu.convertToPdf").to_owned();
        let entity = cx.entity();
        Some(
            div()
                .id("djvu-banner")
                .role(Role::Status)
                .aria_label(SharedString::from(hint.clone()))
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap_3()
                .px_3()
                .py_1()
                .bg(theme.overlay)
                .border_b_1()
                .border_color(theme.border)
                .text_size(px(13. * scale))
                .text_color(theme.text)
                .child(div().flex_1().min_w_0().whitespace_normal().child(hint))
                .child(
                    div()
                        .flex_none()
                        .on_children_prepainted(move |bounds, _, cx| {
                            if let Some(btn_bounds) = bounds.first().copied() {
                                entity.update(cx, |viewer, _| {
                                    viewer
                                        .sidebar_bounds
                                        .insert("djvu-banner-convert", btn_bounds);
                                });
                            }
                        })
                        .child(
                            div()
                                .id("djvu-banner-convert")
                                .role(Role::Button)
                                .keyboard_control(theme)
                                .flex_none()
                                .rounded_md()
                                .px_2p5()
                                .py_1()
                                .bg(theme.primary)
                                .text_color(theme.chrome)
                                .cursor_pointer()
                                .aria_label(SharedString::from(action_label.clone()))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                    viewer.open_output(
                                        crate::shell::commands::Action::ConvertDjvu,
                                        window,
                                        cx,
                                    );
                                }))
                                .child(action_label),
                        ),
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
        let count = format!("{done}/{total}");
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
                viewer.controls.set_picker(false);
                cx.notify();
                match response {
                    Ok(Ok(Some(path)))
                        if viewer
                            .shared()
                            .is_some_and(|s| s.read(cx).key == source.owner) =>
                    {
                        // The conversion dialog takes the keys, unless the
                        // reader has moved elsewhere while choosing.
                        if request.format == output::Format::Pdf && window.focused(cx) == previous {
                            window.focus(&viewer.focus, cx);
                        }
                        viewer.run_output(source, request, path, cx);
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
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let strings = cx.global::<Settings>().active.strings.clone();
        let stop = Stop::default();
        let count = request.pages.len() as u32;
        let chosen = request.pages.clone();
        let format = request.format;
        let readers = cx
            .global::<crate::workspace::session::Session>()
            .readers
            .clone();
        let owner = source.owner;
        self.export.running = Some((Running::Engine(stop.clone(), format), 0, count));
        self.record(
            serde_json::json!({"event":"output-started","pages":count,"format":format.suffix()}),
        );
        self.export._task = Some(cx.spawn(async move |viewer, cx| {
            let (tx, rx) = futures::channel::mpsc::unbounded();
            let work = cx.background_executor().spawn(async move {
                let result = request.run(&source, &path, &stop, &strings, &mut |done, total| {
                    let _ = tx.unbounded_send((done, total));
                });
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
                    cx.notify();
                    return;
                }
                if let Some(opened) = opened {
                    match opened {
                        Ok(pdf) => viewer.open_converted(pdf, &chosen, cx),
                        Err(path) => viewer.open_error("errors.file.open", Some(path), cx),
                    }
                }
                let strings = &cx.global::<Settings>().active.strings;
                viewer.export.last_result = Some(match &result {
                    output::Outcome::Saved { .. } => Ok(()),
                    output::Outcome::Warning(message) => Err(message.clone()),
                    output::Outcome::Cancelled => Err("The export was cancelled.".into()),
                });
                let (outcome, notice, reveal) = match result {
                    output::Outcome::Saved {
                        paths,
                        omitted,
                        dpi_clamped,
                    } => {
                        let first = paths.first().cloned();
                        let title = strings.text(match format {
                            output::Format::MultipageTiff => "export.successTiff",
                            output::Format::Pdf => "localPdf.savedUnnamed",
                            _ => "export.successImages",
                        });
                        let name = |p: &PathBuf| {
                            p.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned()
                        };
                        let mut summary = format!("{title} · {}", name(&paths[0]));
                        if paths.len() > 1 {
                            summary.push_str(&format!(
                                " … {} ({})",
                                name(paths.last().unwrap()),
                                paths.len()
                            ));
                        }
                        if omitted {
                            summary.push_str(" · ");
                            summary.push_str(strings.text("djvu.sourceTextOmitted"));
                        }
                        if let Some((requested, used)) = dpi_clamped {
                            summary.push_str(&format!(
                                " · Exported at {used} DPI (lowered from {requested} DPI)"
                            ));
                        }
                        let warn = omitted || dpi_clamped.is_some();
                        ("saved", Some((summary, warn, None)), first)
                    }
                    output::Outcome::Warning(message) => {
                        let retry = match format {
                            output::Format::Pdf => Action::ConvertDjvu,
                            output::Format::MultipageTiff => Action::ExportTiff,
                            _ => Action::ExportImages,
                        };
                        ("failed", Some((message, true, Some(retry))), None)
                    }
                    output::Outcome::Cancelled => ("cancelled", None, None),
                };
                viewer.export.outcome = notice.map(|(line, warn, retry)| ExportOutcome {
                    line,
                    warn,
                    retry,
                    reveal,
                });
                viewer.record(serde_json::json!({"event":"output-finished","outcome":outcome}));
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
            let work = cx.background_executor().spawn(async move {
                let prepared = print.prepare(&source, pages, &cancel, &mut |done, total| {
                    let _ = tx.unbounded_send((done, total));
                })?;
                crate::print::queues().map(|queues| (prepared, queues))
            });
            let progress = report_progress(viewer.clone(), cx.clone(), rx);
            let (result, ()) = futures::join!(work, progress);
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                viewer.export.running = None;
                if stop.stopped()
                    || !viewer.accepts_input()
                    || !viewer.focus.contains_focused(window, cx)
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
        #[cfg(target_os = "linux")]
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
                prepared.deliver(printer, #[cfg(windows)] stop, #[cfg(target_os="linux")] parent)
            }).await;
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.export.running = None;
                match result {
                    Ok(report) => {
                        let unconfirmed = report["confirmed"] == false;
                        let key = if unconfirmed { "print.unconfirmed" } else { "print.submitted" };
                        viewer.record(serde_json::json!({"event":"print-finished","route":report["route"],"outcome":if unconfirmed {"unconfirmed"} else {"submitted"}}));
                        viewer.export.outcome = Some(ExportOutcome {
                            line: cx.global::<Settings>().active.strings.text(key).to_owned(),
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
        self.export.outcome = Some(ExportOutcome {
            line: cx
                .global::<Settings>()
                .active
                .strings
                .text("print.cancelled")
                .to_owned(),
            warn: false,
            retry: None,
            reveal: None,
        });
        cx.notify();
    }

    fn print_failure(&mut self, error: Error, cx: &mut Context<Self>) {
        self.record(
            serde_json::json!({"event":"print-finished","outcome":"failed","reason":error.code}),
        );
        let strings = &cx.global::<Settings>().active.strings;
        let message = match error.code.as_str() {
            "no-service" => strings.text("print.noService").to_owned(),
            "denied" => strings.text("print.denied").to_owned(),
            _ => strings
                .text("print.failedWithReason")
                .replace("{reason}", &error.message),
        };
        self.export.outcome = Some(ExportOutcome {
            line: message,
            warn: true,
            retry: None,
            reveal: None,
        });
        cx.notify();
    }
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
                line: "Saved".into(),
                warn: false,
                retry: None,
                reveal: Some(std::env::temp_dir().join("page.png")),
            });
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            let ids: Vec<_> = toast.actions.iter().map(|a| a.id.to_string()).collect();
            assert_eq!(ids, ["export-open", "export-reveal-in-folder"]);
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

    #[gpui::test]
    fn later_print_result_does_not_keep_previous_export_reveal_action(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("stale-reveal-action", cx);
        let exported = dir.join("old-export.docx");
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.export.outcome = Some(ExportOutcome {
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
        });
        let _ = fs::remove_dir_all(dir);
    }
}
