//! Combine Files to PDF (M18 piece 3b), after `CombinePdfPage.vue`: files in the order shown, each a
//! row the keyboard moves (Alt+Up, Alt+Down) and removes (Delete); Choose Files adds more, the toggle
//! gives every image page the A4 width, and Combine makes one PDF with progress and Cancel (Escape).
//! The result opens as a new unsaved document in a tab in front; nothing is written next to the inputs
//! until the reader saves it. D28: a list dialog, not a page; no drag and drop, no camera.
use super::{Dialog, Panel, Viewer};
use crate::{
    engine::Error,
    jobs::{self, Stop},
    pilot_edit::{PilotEdit, combine},
    shell::{settings::Settings, theme::Theme},
    ui,
    workspace::{document, session},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, KeyDownEvent, MouseButton, MouseDownEvent,
    PathPromptOptions, Role, SharedString, Window, div, prelude::*, px,
};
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

    pub(super) fn combine_overlay(
        &self,
        shell: &Dialog,
        dialog: &CombineDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let strings = &active.strings;
        let theme = Theme::new(active.dark);
        let max_body_height = (f32::from(window.viewport_size().height) - 220.0).max(160.0);
        let mut body_rows: Vec<(usize, String, String)> = dialog
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                (
                    index,
                    file.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    format!("{}", index + 1),
                )
            })
            .collect();
        let files = dialog.files.len();
        let add = if dialog.files.is_empty() {
            "combinePdf.chooseFiles"
        } else {
            "combinePdf.addMore"
        };
        body_rows.push((files, text(cx, add), String::new()));
        body_rows.push((
            files + 1,
            text(cx, "combinePdf.matchImagePageWidths"),
            if dialog.match_widths { "✓" } else { "—" }.into(),
        ));

        let combine_index = files + 2;
        let clear_index = files + 3;
        let combine_label = match dialog.running {
            Some(_) => text(cx, "combinePdf.combining"),
            None => strings.count("combinePdf.combineCountAction", dialog.files.len()),
        };
        let clear_label = text(cx, "combinePdf.clear");
        let can_combine = dialog.running.is_none() && !dialog.files.is_empty();
        let can_clear = dialog.running.is_none() && !dialog.files.is_empty();

        let mut list = div()
            .id("combine-rows")
            .role(Role::Group)
            .flex()
            .flex_col()
            .gap_1()
            .min_h_0()
            .max_h(px(max_body_height))
            .overflow_y_scroll()
            .track_scroll(&shell.scroll);
        for (index, label, value) in body_rows {
            let selected = index == shell.selected;
            list = list.child(
                div()
                    .id(("combine-row", index))
                    .role(Role::Button)
                    .aria_label(SharedString::from(if value.is_empty() {
                        label.clone()
                    } else {
                        format!("{label} {value}")
                    }))
                    .aria_selected(selected)
                    .when(selected, |s| s.bg(theme.selected).aria_active_descendant())
                    .flex()
                    .justify_between()
                    .items_center()
                    .rounded_md()
                    .px_2()
                    .py_2()
                    .gap_3()
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .child(div().min_w_0().whitespace_normal().child(label))
                    .child(div().flex_none().text_color(theme.primary).child(value))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        if let Some(dialog) = &mut viewer.controls.dialog {
                            dialog.selected = index;
                        }
                        viewer.activate_row(index, 1, window, cx)
                    })),
            );
        }

        // Secondary action left (`Clear`), primary action right (`Combine`).
        let footer_selected = if shell.selected == clear_index {
            Some(0)
        } else if shell.selected == combine_index {
            Some(1)
        } else {
            None
        };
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

        let entity = cx.entity();
        let on_dismiss = entity.clone();
        let on_clear = entity.clone();
        let on_combine = entity;
        let mut modal = ui::Dialog::new(&shell.focus, text(cx, "combinePdf.title"))
            .panel_layout()
            .description(text(cx, "combinePdf.dropDescription"))
            .width(480.)
            .keyboard(false)
            .selected(footer_selected)
            .on_dismiss(text(cx, "common.close"), move |window, cx| {
                on_dismiss.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            })
            .button(
                ui::DialogButton::secondary(clear_label, move |window, cx| {
                    on_clear.update(cx, |viewer, cx| {
                        if let Some(dialog) = &mut viewer.controls.dialog {
                            dialog.selected = clear_index;
                        }
                        viewer.activate_row(clear_index, 1, window, cx)
                    })
                })
                .disabled(!can_clear),
            )
            .button(
                ui::DialogButton::primary(combine_label, move |window, cx| {
                    on_combine.update(cx, |viewer, cx| {
                        if let Some(dialog) = &mut viewer.controls.dialog {
                            dialog.selected = combine_index;
                        }
                        viewer.activate_row(combine_index, 1, window, cx)
                    })
                })
                .disabled(!can_combine),
            )
            .child(list);
        if let Some((line, warning)) = status {
            modal = modal.child(
                div()
                    .id("combine-status")
                    .role(if warning { Role::Alert } else { Role::Status })
                    .aria_label(SharedString::from(line.clone()))
                    .text_color(if warning { theme.warning } else { theme.text })
                    .whitespace_normal()
                    .child(line),
            );
        }
        modal.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn combine_dialog_renders_through_ui_dialog_and_dismisses(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.show_panel(Panel::Combine(CombineDialog::new()), window, cx);
            assert!(viewer.overlay(window, cx).is_some());
            viewer.dismiss(window, cx);
            assert!(viewer.overlay(window, cx).is_none());
        });
    }
}
