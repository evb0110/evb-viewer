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
    ui::{Dialog, DialogButton, IconButton, tokens},
};
use gpui::{
    AnyElement, ClickEvent, Context, Hsla, MouseButton, Role, SharedString, Task, Window, div,
    prelude::*, px, rgba, svg,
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
    /// Non-blocking print warning toast (omitted annotations / layout warnings, matching Stable).
    print_warning: Option<(String, String)>,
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
                Running::PreparingPrint(_) => "print-cancel-requested",
                Running::SystemPrint => return,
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
                Running::SystemPrint => "print.waitingForSystem",
            });
            let line = if matches!(active, Running::SystemPrint) {
                label.to_owned()
            } else {
                format!("{label} · {done}/{total}")
            };
            let mut item = ToastItem::new(format!("export-{tab_id}"), ToastTone::Info, line)
                .lifetime(ToastLifetime::Persistent)
                .dismissible(false);
            if !matches!(active, Running::SystemPrint) {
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

    /// Reload banner shown above an open document when its file changed on disk.
    pub(super) fn disk_reload_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shared = self.shared()?.clone();
        let (pending, dirty, reloading) = {
            let doc = shared.read(cx);
            (
                doc.external_change_pending(),
                self.unsaved(cx) || doc.unsaved() || self.editor.has_local_unsaved(),
                doc.reloading,
            )
        };
        if !pending {
            return None;
        }
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let primary_fg: Hsla = rgba(if active.dark {
            tokens::DARK.primary_fg
        } else {
            tokens::LIGHT.primary_fg
        })
        .into();
        let hint = active
            .strings
            .text(if dirty {
                "fileChanged.bannerDirty"
            } else {
                "fileChanged.banner"
            })
            .to_owned();
        let reload_label = active.strings.text("fileChanged.reload").to_owned();
        let dismiss_label = active.strings.text("common.dismiss").to_owned();
        let dismiss_shared = shared;
        Some(
            div()
                .id("disk-reload-banner")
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
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            svg()
                                .path("ph:arrow-clockwise")
                                .size(px(14. * scale))
                                .flex_none()
                                .text_color(if dirty { theme.error } else { theme.primary }),
                        )
                        .child(div().flex_1().min_w_0().whitespace_normal().child(hint)),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .id("disk-reload-action")
                                .role(Role::Button)
                                .keyboard_control(theme)
                                .flex_none()
                                .rounded_md()
                                .px_2p5()
                                .py_1()
                                .bg(if dirty { theme.error } else { theme.primary })
                                .text_color(primary_fg)
                                .when(reloading, |el| el.opacity(0.6))
                                .when(!reloading, |el| el.cursor_pointer())
                                .aria_label(SharedString::from(reload_label.clone()))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                                    if reloading {
                                        return;
                                    }
                                    let has_unsaved = viewer.unsaved(cx)
                                        || viewer.editor.has_local_unsaved()
                                        || viewer
                                            .shared()
                                            .is_some_and(|shared| shared.read(cx).unsaved());
                                    if has_unsaved {
                                        // Never discard edits on a single banner click: confirm first.
                                        viewer.confirm_reload(window, cx);
                                    } else {
                                        viewer.begin_disk_reload(window, cx);
                                    }
                                }))
                                .child(reload_label),
                        )
                        .child(
                            IconButton::new("disk-reload-dismiss", "ph:x", dismiss_label)
                                .size(px(24. * scale))
                                .icon_size(px(14. * scale))
                                .hover_bg(theme.hover)
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    dismiss_shared.update(cx, |doc, cx| {
                                        doc.dismiss_external_change(cx);
                                    });
                                })),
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
                        ("saved", Some((summary, omitted, None)), first)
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

    #[gpui::test]
    fn disk_reload_banner_validates_before_discarding_confirms_dirty_and_ignores_identical_touch(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            layout::PageBox,
            pilot_edit::{NoteDraft, PilotEdit},
            store::Store,
            workspace::{document::SharedDocument, session},
        };

        let page = PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let (dir, view, cx) = editable_tab("disk-reload-review", cx);
        let store = Store::open(&dir.join("store")).unwrap();
        let shared = cx.update(|_, cx| view.read(cx).shared().expect("shared").clone());
        let path = cx.read(|cx| shared.read(cx).destination());
        let original_bytes = fs::read(&path).unwrap();
        // Attach the test view to the shared document so its initial content hash seeds,
        // matching real `Viewer::bind_owner`.
        cx.update(|_, cx| {
            shared.update(cx, |doc, cx| doc.attach(cx));
        });
        cx.run_until_parked();

        // Point #4: `touch` / atomic-rename with IDENTICAL content changes mtime/inode
        // without changing content -> must update disk_stamp quietly with NO banner.
        #[cfg(unix)]
        let initial_stamp = cx.read(|cx| shared.read(cx).disk_stamp().cloned().unwrap());
        let same_tmp = dir.join("same-content.tmp");
        fs::write(&same_tmp, &original_bytes).unwrap();
        fs::rename(&same_tmp, &path).unwrap();
        cx.update(|_, cx| {
            shared.update(cx, |doc, cx| doc.check_disk_change(cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(
                !doc.external_change_pending(),
                "identical-content touch/rename must not show a false-alarm reload banner"
            );
            #[cfg(unix)]
            assert_ne!(
                doc.disk_stamp(),
                Some(&initial_stamp),
                "identical-content touch/rename should quietly refresh disk_stamp"
            );
        });

        // Truncated 0-byte file (mid-write) must NOT surface the banner or swap.
        fs::write(&path, b"").unwrap();
        cx.update(|_, cx| {
            shared.update(cx, |doc, cx| doc.check_disk_change(cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                !shared.read(cx).external_change_pending(),
                "0-byte truncated file must wait for writer to finish"
            );
        });

        // External write on disk -> stability probe surfaces clean banner.
        fs::write(&path, b"%PDF-1.4\n% external update 1\n").unwrap();
        for _ in 0..2 {
            cx.update(|_, cx| {
                shared.update(cx, |doc, cx| doc.check_disk_change(cx));
            });
            cx.run_until_parked();
        }
        cx.update(|window, cx| {
            assert!(shared.read(cx).external_change_pending());
            window.refresh();
            let _ = window.draw(cx);
            if let Some(tree) = window.debug_a11y_tree_json() {
                assert!(tree.contains("This file changed on disk."));
                assert!(tree.contains("Reload"));
                assert!(tree.contains("Dismiss"));
                assert!(!tree.contains("Reloading will discard your unsaved changes."));
            }
        });

        // Deleting the file hides any dead Reload button and keeps the document open.
        fs::remove_file(&path).unwrap();
        cx.update(|_, cx| {
            shared.update(cx, |doc, cx| doc.check_disk_change(cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                !shared.read(cx).external_change_pending(),
                "deleted file must not show a broken Reload banner"
            );
        });

        // Atomic rename (temp file -> target, as editors save) surfaces banner once stable.
        let tmp = dir.join("sample.pdf.tmp");
        fs::write(&tmp, b"%PDF-1.4\n% atomic rename update\n").unwrap();
        fs::rename(&tmp, &path).unwrap();
        for _ in 0..2 {
            cx.update(|_, cx| {
                shared.update(cx, |doc, cx| doc.check_disk_change(cx));
            });
            cx.run_until_parked();
        }
        cx.read(|cx| assert!(shared.read(cx).external_change_pending()));

        // Dismiss hides the banner for this stamp, and re-checking keeps it hidden.
        cx.update(|_, cx| {
            shared.update(cx, |doc, cx| {
                doc.dismiss_external_change(cx);
                doc.check_disk_change(cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| assert!(!shared.read(cx).external_change_pending()));

        // Clean reload via validated worker path succeeds when replacement opens cleanly.
        fs::write(&path, b"%PDF-1.4\n% clean reload replacement\n").unwrap();
        let _keep_clean_reader = cx.update(|_, cx| {
            cx.global::<session::Session>()
                .readers
                .inert_pdf(path.clone(), page)
        });
        for _ in 0..2 {
            cx.update(|_, cx| {
                shared.update(cx, |doc, cx| doc.check_disk_change(cx));
            });
            cx.run_until_parked();
        }
        let gen_before_clean = cx.read(|cx| shared.read(cx).generation);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.begin_disk_reload(window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(!doc.external_change_pending());
            assert_eq!(doc.generation, gen_before_clean + 1);
            assert!(doc.reloaded_since(gen_before_clean));
        });

        // Point #1 + #2: Dirty document with backed recovery directory + half-typed note draft.
        let recovery_docs = dir.join("store").join("documents");
        cx.update(|_, cx| {
            let rev = crate::engine::file_revision(&path).unwrap();
            let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
            edits.import(vec![], &rev).unwrap();
            let mut next = edits.metadata().clone();
            next.opening = Some(crate::history::metadata::Opening(Some(0)));
            assert!(edits.set_metadata(next).unwrap());
            let mut note = NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
            note.text = "half-typed note that must survive failed reload".into();
            // Persist the recovery directory into `store` so we can verify it survives
            // failed reloads and is retired only when a confirmed reload swaps.
            let permit = std::sync::Arc::new(());
            let mut persisted_notes = std::collections::BTreeMap::new();
            persisted_notes.insert("tab-1".to_owned(), note.clone());
            edits
                .store_drafts(&rev, &persisted_notes, &std::sync::Arc::downgrade(&permit))
                .unwrap();
            shared.update(cx, |doc, cx| {
                doc.set_edits("tab-1", edits, cx);
                doc.set_note("tab-1", Some(note), cx);
                assert!(doc.dirty());
                assert!(doc.unsaved());
            });
        });
        cx.run_until_parked();
        let store_dirs_before: Vec<_> = fs::read_dir(&recovery_docs)
            .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        assert!(
            !store_dirs_before.is_empty(),
            "dirty edits and note draft must create a recovery directory in the store"
        );

        // Damaged non-empty replacement: banner shows, ConfirmReload defaults to Cancel (row 2).
        // Test all three choices: Cancel, Save As..., and Discard and Reload (which fails on
        // Opened::open WITHOUT losing edits, note, recovery directory, or banner).
        let damaged_bytes = b"NOT A VALID PDF AT ALL -- CORRUPT BYTES";
        fs::write(&path, damaged_bytes).unwrap();
        for _ in 0..2 {
            cx.update(|_, cx| {
                shared.update(cx, |doc, cx| doc.check_disk_change(cx));
            });
            cx.run_until_parked();
        }
        let gen_before_fail = cx.read(|cx| shared.read(cx).generation);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.confirm_reload(window, cx));
            let dlg = view.read(cx).dialog_json(cx);
            assert_eq!(dlg["panel"], "confirm-reload");
            assert_eq!(
                dlg["selected"], 2,
                "Cancel button (index 2) must be focused by default"
            );
            window.refresh();
            let _ = window.draw(cx);
            if let Some(tree) = window.debug_a11y_tree_json() {
                assert!(tree.contains("Save As"));
                assert!(tree.contains("Discard and Reload"));
                assert!(tree.contains("Cancel"));
            }
            // Choice 1: Cancel (index 2) closes dialog without discarding.
            view.update(cx, |viewer, cx| viewer.activate_row(2, 1, window, cx));
            assert!(view.read(cx).controls.dialog_kind().is_none());
            assert!(shared.read(cx).dirty());
            assert!(shared.read(cx).external_change_pending());

            // Choice 2: Save As... (index 0) prompts for a new path and leaves changed file alone.
            view.update(cx, |viewer, cx| viewer.confirm_reload(window, cx));
            view.update(cx, |viewer, cx| viewer.activate_row(0, 1, window, cx));
        });
        assert!(
            cx.did_prompt_for_new_path(),
            "Save As... from ConfirmReload must open the new-path save picker"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            damaged_bytes,
            "Save As... from ConfirmReload must leave the changed disk file alone"
        );
        cx.update(|window, cx| {
            // Choice 3: Discard and Reload (index 1) validates on worker first and fails cleanly.
            view.update(cx, |viewer, cx| viewer.confirm_reload(window, cx));
            view.update(cx, |viewer, cx| viewer.activate_row(1, 1, window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(
                doc.dirty(),
                "failed reload on damaged file must keep unsaved edits"
            );
            assert!(
                !doc.notes_snapshot().is_empty(),
                "failed reload on damaged file must keep half-typed note draft"
            );
            assert!(
                doc.external_change_pending(),
                "failed reload must keep the reload banner visible"
            );
            assert_eq!(
                doc.generation, gen_before_fail,
                "failed reload must not bump generation"
            );
            assert!(
                store_dirs_before.iter().all(|p| p.exists()),
                "failed reload must not retire the recovery directory"
            );
            let toasts = view.read(cx).collect_toasts("tab-1", &view, cx);
            let toast_titles: Vec<&str> = toasts.iter().map(|t| t.title.as_ref()).collect();
            assert!(
                toasts.iter().any(|t| {
                    t.title.contains("Could not reload the file.")
                        || t.description
                            .as_deref()
                            .is_some_and(|d| d.contains("Could not reload the file."))
                }),
                "failed reload must show the localized reload error toast: {toast_titles:?}"
            );
        });

        // Truncated non-empty PDF replacement: edits, note, recovery dir, and banner all survive.
        fs::write(&path, b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog").unwrap();
        for _ in 0..2 {
            cx.update(|_, cx| {
                shared.update(cx, |doc, cx| doc.check_disk_change(cx));
            });
            cx.run_until_parked();
        }
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.begin_disk_reload(window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(doc.dirty(), "truncated PDF reload must preserve edits");
            assert!(
                !doc.notes_snapshot().is_empty(),
                "truncated PDF reload must preserve half-typed note"
            );
            assert!(doc.external_change_pending());
            assert!(store_dirs_before.iter().all(|p| p.exists()));
        });

        // Point #3: New edits arriving WHILE Reload is opening on the worker abort the swap
        // and re-open the confirmation dialog without losing the new edits.
        fs::write(&path, b"%PDF-1.4\n% valid replacement while editing\n").unwrap();
        let _keep_dirty_reader = cx.update(|_, cx| {
            cx.global::<session::Session>()
                .readers
                .inert_pdf(path.clone(), page)
        });
        for _ in 0..2 {
            cx.update(|_, cx| {
                shared.update(cx, |doc, cx| doc.check_disk_change(cx));
            });
            cx.run_until_parked();
        }
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.begin_disk_reload(window, cx));
            // Simulate a new edit arriving before the background open task completes.
            shared.update(cx, |doc, cx| {
                let mut note = NoteDraft::sticky(0, page, [40., 160.], "#ffd400").unwrap();
                note.text = "typed while reload was opening".into();
                doc.set_note("tab-1", Some(note), cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(
                doc.dirty(),
                "edit made during open must abort swap and keep edits"
            );
            assert_eq!(doc.generation, gen_before_fail);
            assert_eq!(
                view.read(cx).dialog_json(cx)["panel"],
                "confirm-reload",
                "edit made during open must re-prompt the confirm dialog"
            );
        });

        // Now confirm Discard and Reload cleanly without concurrent edits -> swaps cleanly.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.activate_row(1, 1, window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(!doc.dirty());
            assert!(doc.notes_snapshot().is_empty());
            assert!(!doc.external_change_pending());
            assert_eq!(doc.generation, gen_before_fail + 1);
            assert!(
                store_dirs_before.iter().all(|p| !p.exists()),
                "confirmed Discard and Reload must retire the old recovery directory after swap"
            );
        });

        // Keep SharedDocument unused warning away if needed.
        let _ = std::any::type_name::<SharedDocument>();
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn save_after_dismiss_still_conflicts_and_never_overwrites_external_change(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            layout::PageBox, pilot_edit::PilotEdit, store::Store,
            workspace::document::SharedDocument,
        };

        let dir = crate::store::testing::scratch("save-after-dismiss-conflict");
        crate::viewport::tab::tests::install(cx, None, None);
        let path = dir.join("doc.pdf");
        let initial = b"%PDF-1.4\n% initial file\n";
        fs::write(&path, initial).unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store));
        edits.import(vec![], &revision).unwrap();
        let mut next = edits.metadata().clone();
        next.opening = Some(crate::history::metadata::Opening(Some(0)));
        assert!(edits.set_metadata(next).unwrap());

        let shared = cx.update(|cx| {
            cx.new(|cx| SharedDocument::new(path.clone(), revision.clone(), Some(edits), cx))
        });

        // Another program modifies the file on disk.
        let external = b"%PDF-1.4\n% written externally by another program\n";
        fs::write(&path, external).unwrap();
        for _ in 0..2 {
            cx.update(|cx| {
                shared.update(cx, |doc, cx| doc.check_disk_change(cx));
            });
            cx.run_until_parked();
        }
        cx.read(|cx| assert!(shared.read(cx).external_change_pending()));

        // Reader dismisses the reload banner.
        cx.update(|cx| {
            shared.update(cx, |doc, cx| doc.dismiss_external_change(cx));
        });
        cx.read(|cx| assert!(!shared.read(cx).external_change_pending()));

        // Attempting to Save after Dismiss must still detect the conflict and NEVER overwrite.
        let page = PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let ticket = cx
            .update(|cx| {
                shared.update(cx, |doc, cx| {
                    doc.begin_save(None, &revision, std::sync::Arc::from([page]), false, cx)
                })
            })
            .expect("save admitted")
            .expect("save ticket");
        let done = ticket.run();
        let outcome = cx.update(|cx| shared.update(cx, |doc, cx| doc.finish_save(done, cx)));
        assert!(
            outcome.is_err(),
            "Save after dismissing external change must conflict and refuse silent overwrite"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            external,
            "external file on disk must not be overwritten after dismissing reload banner"
        );
        cx.read(|cx| assert!(shared.read(cx).dirty()));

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
