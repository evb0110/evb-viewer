//! Combine Files to PDF (M18 piece 3b), after `CombinePdfPage.vue`: files in the order shown, each a
//! row the keyboard moves (Alt+Up, Alt+Down) and removes (Delete); Choose Files adds more, the toggle
//! gives every image page the A4 width, and Combine makes one PDF with progress and Cancel (Escape).
//! The result opens as a new unsaved document in a tab in front; nothing is written next to the inputs
//! until the reader saves it. D28: a list dialog, not a page; no drag and drop, no camera.
use super::{Dialog, Panel, Viewer, sheet::Sheet};
use crate::{
    engine::Error,
    jobs::{self, Stop},
    pilot_edit::{PilotEdit, combine},
    shell::settings::Settings,
    workspace::{document, session},
};
use gpui::{App, Context, KeyDownEvent, PathPromptOptions, Window};
use serde_json::json;
use std::path::PathBuf;

pub(in crate::viewport) struct CombineDialog {
    files: Vec<PathBuf>,
    match_widths: bool,
    /// The run and its progress, while it runs.
    running: Option<(Stop, u32, u32)>,
    status: Option<(String, bool)>,
}

enum Ran {
    Progress(u32, u32),
    Done(Box<Result<(PilotEdit, PathBuf, u64), Option<Error>>>),
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl CombineDialog {
    pub(in crate::viewport) fn new() -> Self {
        Self {
            files: Vec::new(),
            match_widths: false,
            running: None,
            status: None,
        }
    }

    pub(super) fn stop(&self) {
        if let Some((stop, ..)) = &self.running {
            stop.stop();
        }
    }

    fn rows(&self) -> usize {
        self.files.len() + 4
    }
}

impl Viewer {
    fn combine_dialog(&mut self) -> Option<(&mut usize, &mut CombineDialog)> {
        match &mut self.controls.dialog {
            Some(Dialog {
                panel: Panel::Combine(dialog),
                selected,
                ..
            }) => Some((selected, dialog)),
            _ => None,
        }
    }

    /// The rows for the diagnostic log: each file by name, then the four actions.
    pub(super) fn combine_rows(&self) -> Vec<String> {
        let Some(Dialog {
            panel: Panel::Combine(dialog),
            ..
        }) = &self.controls.dialog
        else {
            return Vec::new();
        };
        let mut rows: Vec<String> = dialog
            .files
            .iter()
            .map(|file| {
                format!(
                    "file:{}",
                    file.file_name().unwrap_or_default().to_string_lossy()
                )
            })
            .collect();
        rows.push("add".into());
        rows.push(format!("match-widths:{}", dialog.match_widths));
        rows.push(format!("combine:{}", dialog.running.is_some()));
        rows.push("clear".into());
        rows
    }

    pub(super) fn combine_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((selected, dialog)) = self.combine_dialog() else {
            return;
        };
        *selected = index;
        let files = dialog.files.len();
        if dialog.running.is_some() || index < files {
            return;
        }
        match index - files {
            0 => self.combine_pick(cx),
            1 => dialog.match_widths = !dialog.match_widths,
            2 if files > 0 => self.combine_run(cx),
            3 => {
                dialog.files.clear();
                dialog.status = None;
                *selected = 0;
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn combine_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let Some((selected, dialog)) = self.combine_dialog() else {
            return false;
        };
        let row = *selected;
        let rows = dialog.rows();
        let files = dialog.files.len();
        match key {
            "escape" => {
                if let Some((stop, ..)) = &dialog.running {
                    stop.stop();
                } else {
                    self.dismiss(window, cx);
                }
            }
            "up" | "down" if m.alt && row < files && dialog.running.is_none() => {
                let to = if key == "up" {
                    row.checked_sub(1)
                } else {
                    Some(row + 1)
                };
                if let Some(to) = to.filter(|to| *to < files) {
                    dialog.files.swap(row, to);
                    *selected = to;
                }
            }
            "tab" | "down" | "up" => {
                let back = key == "up" || (key == "tab" && m.shift);
                *selected = if back {
                    (row + rows - 1) % rows
                } else {
                    (row + 1) % rows
                };
            }
            "delete" | "backspace" if row < files && dialog.running.is_none() => {
                dialog.files.remove(row);
                *selected = row.min(dialog.files.len());
            }
            "enter" | "space" if !event.is_held => self.combine_row(row, cx),
            _ => {}
        }
        cx.notify();
        true
    }

    fn combine_pick(&mut self, cx: &mut Context<Self>) {
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(text(cx, "combinePdf.chooseFiles").into()),
        });
        self.controls.set_picker(true);
        cx.spawn(async move |this, cx| {
            let outcome = response.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.controls.set_picker(false);
                let Ok(Ok(Some(paths))) = outcome else {
                    return;
                };
                let skipped = paths
                    .iter()
                    .filter(|path| !combine::combinable(path))
                    .count();
                let strings = cx.global::<Settings>().active.strings.clone();
                if let Some((_, dialog)) = viewer.combine_dialog() {
                    dialog
                        .files
                        .extend(paths.into_iter().filter(|path| combine::combinable(path)));
                    dialog.status = (skipped > 0)
                        .then(|| (strings.count("combinePdf.unsupportedFiles", skipped), true));
                }
                viewer.record(json!({"event": "combine-files", "skipped": skipped}));
                cx.notify();
            });
        })
        .detach();
    }

    fn combine_run(&mut self, cx: &mut Context<Self>) {
        let store = cx.global::<session::Session>().store.clone();
        let owner = session::next_key(cx);
        let Some((_, dialog)) = self.combine_dialog() else {
            return;
        };
        let Some(store) = store else {
            dialog.status = Some((String::new(), true));
            return;
        };
        let stop = Stop::default();
        let total = dialog.files.len() as u32;
        dialog.running = Some((stop.clone(), 0, total));
        dialog.status = None;
        let files = dialog.files.clone();
        let match_widths = dialog.match_widths;
        self.record(
            json!({"event": "combine-started", "files": files.len(), "matchWidths": match_widths}),
        );
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        std::thread::spawn(move || {
            let progress = tx.clone();
            let result = jobs::app()
                .map_err(|error| Some(Error::from(error)))
                .and_then(|supervisor| {
                    combine::combine(
                        &supervisor,
                        owner,
                        &files,
                        match_widths,
                        &stop,
                        &mut |d, t| {
                            let _ = progress.unbounded_send(Ran::Progress(d, t));
                        },
                    )
                })
                .and_then(|output| {
                    let name = combine::combined_name(&files);
                    let pages = crate::engine::read_page_sizes(&output.path)
                        .map_err(Some)?
                        .pages
                        .len() as u64;
                    let edits = PilotEdit::generated_in(&store, name.clone(), &output.path)
                        .map_err(Some)?;
                    // A Cancel that came while the result was being kept still wins: nothing opens.
                    if stop.stopped() {
                        let _ = edits.retire(true);
                        return Err(None);
                    }
                    Ok((edits, name, pages))
                });
            let _ = tx.unbounded_send(Ran::Done(Box::new(result)));
        });
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while let Some(event) = rx.next().await {
                let done = matches!(event, Ran::Done(_));
                let _ = this.update(cx, |viewer, cx| viewer.combine_event(event, cx));
                if done {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn combine_event(&mut self, event: Ran, cx: &mut Context<Self>) {
        let failed = text(cx, "combinePdf.combineFailed");
        match event {
            Ran::Progress(done, total) => {
                if let Some((_, dialog)) = self.combine_dialog()
                    && let Some(running) = &mut dialog.running
                {
                    (running.1, running.2) = (done, total);
                }
            }
            Ran::Done(result) => {
                let result = *result;
                if let Some((_, dialog)) = self.combine_dialog() {
                    dialog.running = None;
                }
                match result {
                    Ok((edits, name, pages)) => {
                        self.record(json!({"event": "combined", "pages": pages,
                            "name": name.file_name().unwrap_or_default().to_string_lossy()}));
                        let made = document::recovered(name, edits, Default::default(), cx);
                        // The new tab in front takes the focus the dialog had.
                        if self.combine_dialog().is_some() {
                            self.controls.dialog = None;
                        }
                        cx.emit(super::super::TabEvent::OpenDocument(made));
                    }
                    Err(None) => self.record(json!({"event": "combine-cancelled"})),
                    Err(Some(error)) => {
                        // A file the engine could not read is named; the list stays as it was.
                        let file = (error.code == "input").then(|| error.message.clone());
                        self.record(
                            json!({"event": "combine-failed", "code": error.code, "file": file}),
                        );
                        if let Some((_, dialog)) = self.combine_dialog() {
                            let line =
                                file.map_or(failed.clone(), |file| format!("{failed} {file}"));
                            dialog.status = Some((line, true));
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn combine_sheet(&self, dialog: &CombineDialog, cx: &App) -> Sheet {
        let strings = &cx.global::<Settings>().active.strings;
        let mut rows: Vec<(String, String)> = dialog
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                (
                    file.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    format!("{}", index + 1),
                )
            })
            .collect();
        let add = if dialog.files.is_empty() {
            "combinePdf.chooseFiles"
        } else {
            "combinePdf.addMore"
        };
        rows.push((text(cx, add), String::new()));
        rows.push((
            text(cx, "combinePdf.matchImagePageWidths"),
            if dialog.match_widths { "✓" } else { "—" }.into(),
        ));
        let combine = match dialog.running {
            Some(_) => text(cx, "combinePdf.combining"),
            None => strings.count("combinePdf.combineCountAction", dialog.files.len()),
        };
        rows.push((combine, String::new()));
        rows.push((text(cx, "combinePdf.clear"), String::new()));
        let status = match &dialog.running {
            Some((_, done, total)) => Some((
                format!(
                    "{} · {}",
                    text(cx, "combinePdf.progressTitle"),
                    text(cx, "combinePdf.progressDetail")
                        .replace("{processed}", &done.to_string())
                        .replace("{total}", &total.to_string())
                ),
                false,
            )),
            None => dialog
                .status
                .clone()
                .or_else(|| Some((text(cx, "combinePdf.outputHint"), false))),
        };
        Sheet {
            title: text(cx, "combinePdf.title"),
            description: text(cx, "combinePdf.dropDescription"),
            rows,
            status,
            extra: None,
            width: 480.,
        }
    }
}
