//! Export DOCX from a view (A05, `export-docx`, Ctrl+Shift+E): the destination comes from the save
//! dialog, the text from the bytes the view shows with the text review's drafts, and a status line
//! reports pages read with Cancel, then the outcome.
use super::Viewer;
use crate::{
    ocr::{
        export::{self, Cancel, Outcome, Request},
        registry,
        session::fill,
    },
    shell::{
        settings::Settings,
        status,
        theme::{KeyboardControl, Theme},
    },
};
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, Role, SharedString, Task, div, prelude::*,
};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Export {
    running: Option<(Cancel, u32, u32)>,
    /// The outcome line and whether it warns.
    outcome: Option<(String, bool)>,
    _task: Option<Task<()>>,
}

impl Viewer {
    pub(super) fn exporting(&self) -> bool {
        self.docx.running.is_some()
    }

    /// Asks where, then writes the DOCX of the document as the views show it.
    pub(super) fn export_docx(&mut self, cx: &mut Context<Self>) {
        if self.exporting() {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (source, input, reviewed, fallback_rtl) = {
            let document = shared.read(cx);
            let fallback_rtl = document
                .ocr
                .settings
                .languages
                .iter()
                .any(|code| registry::language(code).is_some_and(|l| l.rtl));
            (
                document.destination(),
                document.view_path(),
                document.review.snapshot(),
                fallback_rtl,
            )
        };
        let pages = self.pages().len() as u32;
        let directory = source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_owned();
        let name = source
            .file_stem()
            .map(|stem| format!("{}.docx", stem.to_string_lossy()))
            .unwrap_or_else(|| "document.docx".into());
        let destination = cx.prompt_for_new_path(&directory, Some(&name));
        self.docx.outcome = None;
        let mut request = Request {
            input,
            pages,
            destination: PathBuf::new(),
            reviewed,
            fallback_rtl,
        };
        self.docx._task = Some(cx.spawn(async move |viewer, cx| {
            let Ok(Ok(Some(path))) = destination.await else {
                return;
            };
            request.destination = path;
            let cancel = Cancel::default();
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<(u32, u32)>();
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.docx.running = Some((cancel.clone(), 0, request.pages));
                viewer.record(serde_json::json!({"event": "docx-started", "pages": request.pages}));
                cx.notify();
            });
            let name = request
                .destination
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let stop = cancel.clone();
            let work = cx.background_executor().spawn(async move {
                export::run(&request, &stop, &|done, total| {
                    let _ = tx.unbounded_send((done, total));
                })
            });
            let progress = {
                let viewer = viewer.clone();
                let mut cx = cx.clone();
                async move {
                    use futures::StreamExt;
                    while let Some((done, total)) = rx.next().await {
                        let _ = viewer.update(&mut cx, |viewer, cx| {
                            if let Some((_, d, t)) = &mut viewer.docx.running {
                                (*d, *t) = (done, total);
                            }
                            cx.notify();
                        });
                    }
                }
            };
            let (result, ()) = futures::join!(work, progress);
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.docx.running = None;
                let strings = &cx.global::<Settings>().active.strings;
                let (event, outcome) = match result {
                    Ok(Outcome::Saved { unavailable }) if unavailable.is_empty() => (
                        "saved",
                        (
                            format!(
                                "{} · {}",
                                strings.text("notifications.docxSavedTitle"),
                                fill(
                                    strings.text("notifications.docxSavedDescription"),
                                    &[("name", name)]
                                )
                            ),
                            false,
                        ),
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
                            (
                                format!(
                                    "{} · {}",
                                    strings.text("notifications.docxSavedTitle"),
                                    fill(
                                        strings.text("notifications.docxPartialDescription"),
                                        &[("name", name), ("pages", listed)]
                                    )
                                ),
                                true,
                            ),
                        )
                    }
                    Ok(Outcome::NoText) => (
                        "no-text",
                        (strings.text("errors.ocr.noText").to_owned(), true),
                    ),
                    Ok(Outcome::Cancelled) => (
                        "cancelled",
                        (
                            format!(
                                "{} · {}",
                                strings.text("toolbar.exportDocx"),
                                strings.text("annotations.replyStatus.cancelled")
                            ),
                            false,
                        ),
                    ),
                    Err(_) => (
                        "failed",
                        (strings.text("errors.ocr.exportDocx").to_owned(), true),
                    ),
                };
                viewer.record(serde_json::json!({"event": "docx-finished", "outcome": event}));
                viewer.docx.outcome = Some(outcome);
                cx.notify();
            });
        }));
    }

    pub(super) fn cancel_docx(&mut self, cx: &mut Context<Self>) {
        if let Some((cancel, ..)) = &self.docx.running {
            cancel.cancel();
            self.record(serde_json::json!({"event": "docx-cancel-requested"}));
            cx.notify();
        }
    }

    /// The export's status line: pages read with Cancel, then its outcome until dismissed.
    pub(super) fn docx_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let strings = &settings.active.strings;
        let running = self.exporting();
        let (message, warn) = if let Some((_, done, total)) = &self.docx.running {
            let line = format!("{} · {done}/{total}", strings.text("toolbar.exportDocx"));
            (
                status::progress(
                    "docx-status",
                    line.clone(),
                    Some((f64::from(*done), f64::from(*total))),
                )
                .child(line),
                false,
            )
        } else {
            let (line, warn) = self.docx.outcome.as_ref()?;
            (
                status::outcome("docx-status", line.clone(), *warn).child(line.clone()),
                *warn,
            )
        };
        let action = if running {
            strings.text("toolbar.cancelDocxExport")
        } else {
            strings.text("common.dismiss")
        }
        .to_owned();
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
                .child(
                    div()
                        .id("docx-status-action")
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(SharedString::from(action.clone()))
                        .cursor_pointer()
                        .text_color(theme.primary)
                        .child(action)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            if running {
                                viewer.cancel_docx(cx);
                            } else {
                                viewer.docx.outcome = None;
                                cx.notify();
                            }
                        })),
                )
                .into_any_element(),
        )
    }
}
