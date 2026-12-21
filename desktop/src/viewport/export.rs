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
        settings::Settings,
        status,
        theme::{KeyboardControl, Theme},
    },
};
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, Role, SharedString, Task, Window, div,
    prelude::*, px,
};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Export {
    running: Option<(Running, u32, u32)>,
    /// The outcome line, whether it warns, and whether it offers DjVu Retry.
    outcome: Option<(String, bool, bool)>,
    /// Output file to reveal in the file manager after a completed export (W44).
    reveal: Option<PathBuf>,
    _task: Option<Task<()>>,
}

enum Running {
    Docx(Stop),
    Engine(Stop, output::Format),
    PreparingPrint(Stop),
    SystemPrint,
}

impl Running {
    fn stop(&self) {
        match self {
            Self::Docx(stop) | Self::Engine(stop, _) | Self::PreparingPrint(stop) => stop.stop(),
            Self::SystemPrint => {}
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
        self.export.running = running.then_some((Running::SystemPrint, 0, 1));
    }

    pub(super) fn exporting_docx(&self) -> bool {
        matches!(self.export.running, Some((Running::Docx(_), ..)))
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
                viewer.export.reveal = None;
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
                            false,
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
                                false,
                            )),
                        )
                    }
                    Ok(Outcome::NoText) => (
                        "no-text",
                        Some((strings.text("errors.ocr.noText").to_owned(), true, false)),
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
                            false,
                        )),
                    ),
                    Err(message) => ("failed", Some((message, true, false))),
                };
                viewer.record(serde_json::json!({"event": "docx-finished", "outcome": event}));
                viewer.export.reveal =
                    matches!(event, "saved" | "partial").then_some(reveal_target);
                viewer.export.outcome = outcome;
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
                Running::PreparingPrint(_) => "print-cancel-requested",
                Running::SystemPrint => return,
            };
            self.record(serde_json::json!({"event": event}));
            cx.notify();
        }
    }

    /// The export's status line: pages read with Cancel, then its outcome until dismissed.
    pub(super) fn export_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let strings = &settings.active.strings;
        let running = self.exporting();
        let (message, warn, retry_djvu) = if let Some((active, done, total)) = &self.export.running
        {
            let label = strings.text(match active {
                Running::Docx(_) => "toolbar.exportDocx",
                Running::Engine(_, format) => format.status(),
                Running::PreparingPrint(_) => "print.preparing",
                Running::SystemPrint => "print.waitingForSystem",
            });
            let (line, amount) = if matches!(active, Running::SystemPrint) {
                (label.to_owned(), None)
            } else {
                (
                    format!("{label} · {done}/{total}"),
                    Some((f64::from(*done), f64::from(*total))),
                )
            };
            (
                status::progress("docx-status", line.clone(), amount).child(line),
                false,
                false,
            )
        } else {
            let (line, warn, retry_djvu) = self.export.outcome.as_ref()?;
            (
                status::outcome("docx-status", line.clone(), *warn).child(line.clone()),
                *warn,
                *retry_djvu,
            )
        };
        let action = if running {
            strings.text(
                if matches!(self.export.running, Some((Running::Docx(_), ..))) {
                    "toolbar.cancelDocxExport"
                } else {
                    "common.cancel"
                },
            )
        } else {
            strings.text("common.dismiss")
        }
        .to_owned();
        let reveal_path = (!running).then(|| self.export.reveal.clone()).flatten();
        let reveal_label = strings.text("status.showInFolder").to_owned();
        let retry_label = strings.text("common.retry").to_owned();
        Some(
            div()
                .flex()
                .flex_none()
                .px_3()
                .py_1()
                .gap_3()
                .items_center()
                .bg(theme.overlay)
                .text_sm()
                .text_color(if warn { theme.warning } else { theme.muted })
                .child(message.flex_1().min_w_0().whitespace_normal())
                .when(!running && retry_djvu, |line| {
                    line.child(
                        div()
                            .id("djvu-retry-convert")
                            .role(Role::Button)
                            .keyboard_control(theme)
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .aria_label(SharedString::from(retry_label.clone()))
                            .cursor_pointer()
                            .text_color(theme.primary)
                            .child(retry_label)
                            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                viewer.export.outcome = None;
                                viewer.open_output(
                                    crate::shell::commands::Action::ConvertDjvu,
                                    window,
                                    cx,
                                );
                            })),
                    )
                })
                .when_some(reveal_path, |line, path| {
                    line.child(
                        div()
                            .id("export-reveal-in-folder")
                            .role(Role::Button)
                            .keyboard_control(theme)
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .aria_label(SharedString::from(reveal_label.clone()))
                            .cursor_pointer()
                            .text_color(theme.primary)
                            .child(reveal_label)
                            .on_click(move |_: &ClickEvent, _, cx| {
                                let _ = crate::shell::reveal::reveal_in_folder(&path, cx);
                            }),
                    )
                })
                .when(
                    !matches!(self.export.running, Some((Running::SystemPrint, ..))),
                    |line| {
                        line.child(
                            div()
                                .id("docx-status-action")
                                .role(Role::Button)
                                .keyboard_control(theme)
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .aria_label(SharedString::from(action.clone()))
                                .cursor_pointer()
                                .text_color(theme.primary)
                                .child(action)
                                .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                                    if running {
                                        viewer.cancel_export(cx);
                                    } else {
                                        viewer.export.outcome = None;
                                        viewer.export.reveal = None;
                                        cx.notify();
                                    }
                                })),
                        )
                    },
                )
                .into_any_element(),
        )
    }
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
        if !is_djvu || self.converting() {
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

    pub(super) fn conversion_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let title = active.strings.text("djvu.overlayConverting").to_owned();
        let cancel = active.strings.text("common.cancel").to_owned();
        let (_, done, total) = self.export.running.as_ref().unwrap();
        let label = format!("{title} · {done}/{total}");
        let fill = if *total > 0 {
            ((*done as f32) / ((*total).max(1) as f32)).clamp(0.0, 1.0)
        } else {
            0.15
        };
        div()
            .id("conversion-progress")
            .role(Role::Dialog)
            .aria_label(SharedString::from(label.clone()))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.chrome)
            .text_color(theme.text)
            .child(
                div()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.overlay)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .w(px(360. * scale))
                    .max_w_full()
                    .text_size(px(14. * scale))
                    .child(label)
                    .child(
                        div()
                            .w_full()
                            .h(px(6. * scale))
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
                    .child(
                        div()
                            .id("cancel-conversion")
                            .role(Role::Button)
                            .track_focus(&self.focus)
                            .aria_label(SharedString::from(cancel.clone()))
                            .rounded_md()
                            .px_3()
                            .py_2()
                            .bg(theme.selected)
                            .text_color(theme.primary)
                            .cursor_pointer()
                            .child(cancel)
                            .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                viewer.cancel_export(cx)
                            })),
                    ),
            )
            .into_any_element()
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
        let response = cx.prompt_for_new_path(folder, Some(&name));
        self.controls.set_picker(true);
        self.export.outcome = None;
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
                        if request.format == output::Format::Pdf
                            && viewer.focus.contains_focused(window, cx)
                        {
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
                        Ok(pdf) => {
                            viewer.release(cx);
                            viewer.accept(pdf, cx);
                        }
                        Err(path) => viewer.open_error("errors.file.open", Some(path), cx),
                    }
                }
                let strings = &cx.global::<Settings>().active.strings;
                let (outcome, notice, reveal) = match result {
                    output::Outcome::Saved { paths, omitted } => {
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
                        ("saved", Some((summary, omitted, false)), first)
                    }
                    output::Outcome::Warning(message) => (
                        "failed",
                        Some((message, true, format == output::Format::Pdf)),
                        None,
                    ),
                    output::Outcome::Cancelled => ("cancelled", None, None),
                };
                viewer.export.outcome = notice;
                viewer.export.reveal = reveal;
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
                        if prepared.omitted > 0
                            || !prepared.warnings.is_empty()
                            || !queues.is_empty()
                        {
                            viewer.confirm_print(prepared, queues, window, cx);
                        } else {
                            viewer.deliver_print(prepared, None, window, cx);
                        }
                    }
                    Err(error) => viewer.print_failure(error, cx),
                }
            });
        }));
        cx.notify();
    }

    // Once the native dialog owns the job only it can cancel. Keep the PDF in
    // the worker, even if its tab disappears before the system returns.
    pub(super) fn deliver_print(
        &mut self,
        prepared: output::Prepared,
        printer: Option<String>,
        _window: &Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "linux")]
        let parent = crate::print::dialog_parent(_window);
        self.export.running = Some((Running::SystemPrint, 0, prepared.sheets));
        self.export._task = Some(cx.spawn(async move |viewer, cx| {
            let result = cx.background_executor().spawn(async move {
                prepared.deliver(printer, #[cfg(target_os="linux")] parent)
            }).await;
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.export.running = None;
                match result {
                    Ok(report) => {
                        let unconfirmed = report["confirmed"] == false;
                        let key = if unconfirmed { "print.unconfirmed" } else { "print.submitted" };
                        viewer.record(serde_json::json!({"event":"print-finished","route":report["route"],"outcome":if unconfirmed {"unconfirmed"} else {"submitted"}}));
                        viewer.export.outcome = Some((cx.global::<Settings>().active.strings.text(key).to_owned(), unconfirmed, false));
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
        self.export.outcome = Some((
            cx.global::<Settings>()
                .active
                .strings
                .text("print.cancelled")
                .to_owned(),
            false,
            false,
        ));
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
        self.export.outcome = Some((message, true, false));
        cx.notify();
    }
}
