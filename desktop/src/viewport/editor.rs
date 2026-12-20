//! The reader owns one document, one active draft and one pending user action.
//! Only the real engine decides if a FreeText appearance can be saved.
use super::{Document, Error, Opened, PageBox, PilotEdit, TOOLBAR, Viewer};
use crate::field::Field;
use crate::pilot_edit::Saved;
use gpui::{
    AnyElement, ClickEvent, Context, Entity, Focusable, MouseButton, MouseDownEvent, Pixels, Point,
    PromptLevel, Role, SharedString, Window, div, prelude::*, px, rgb,
};
use serde_json::json;
use std::path::Path;

struct Draft {
    field: Entity<Field>,
    number: usize,
    rect: [f64; 4],
}

#[derive(Default)]
pub(super) struct Editor {
    tools: bool,
    placing: bool,
    draft: Option<Draft>,
    busy: bool,
    message: String,
}

impl Editor {
    pub(super) fn composing(&self) -> bool {
        self.draft.is_some()
    }

    pub(super) fn show(&mut self) {
        self.tools = true;
    }

    pub(super) fn reset_tools(&mut self) {
        if !self.busy && self.draft.is_none() {
            *self = Self::default();
        }
    }

    pub(super) fn feedback(&mut self, message: impl Into<String>) {
        self.tools = true;
        self.placing = false;
        self.message = message.into();
    }

    fn blocked(&self) -> bool {
        self.busy || self.composing()
    }
}

fn note_rect(page: PageBox, [x, y]: [f64; 2]) -> [f64; 4] {
    let [left, bottom, right, top] = page.view_box;
    let w = (270. / page.user_unit).min(right - left);
    let h = (96. / page.user_unit).min(top - bottom);
    let x = x.clamp(left, (right - w).max(left));
    let y = y.clamp((bottom + h).min(top), top);
    [x, (y - h).max(bottom), (x + w).min(right), y]
}

impl Viewer {
    pub(super) fn editable(&self) -> bool {
        self.document
            .as_ref()
            .is_some_and(|doc| doc.edits.is_some())
    }

    fn edit_snapshot(&self) -> Option<(&Document, PilotEdit)> {
        let document = self.document.as_ref()?;
        Some((document, document.edits.clone()?))
    }

    pub(super) fn may_close(
        &mut self,
        whole_window: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor.busy {
            return false;
        }
        let dirty = self
            .document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .is_some_and(PilotEdit::dirty);
        if !dirty && !self.editor.composing() {
            return true;
        }
        self.editor.busy = true;
        let choice = window.prompt(
            PromptLevel::Warning,
            "Discard unsaved edits?",
            Some("Choose Cancel to keep editing or save a copy."),
            &["Cancel", "Discard"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let discard = matches!(choice.await, Ok(1));
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.editor.busy = false;
                if discard {
                    viewer.close(cx);
                    if whole_window {
                        window.remove_window();
                    } else {
                        window.focus(&viewer.focus, cx);
                    }
                } else if let Some(draft) = &viewer.editor.draft {
                    window.focus(&draft.field.focus_handle(cx), cx);
                }
                cx.notify();
            });
        })
        .detach();
        false
    }

    pub(super) fn highlight(&mut self, cx: &mut Context<Self>) {
        if self.editor.blocked() {
            return;
        }
        let Some((doc, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let selection = doc.text.selected();
        let result = match selection.as_slice() {
            [(number, selected)] => {
                edits.highlight(*number as u32 - 1, doc.pages[*number - 1], &selected.quads)
            }
            _ => Err(Error::new(
                "selection",
                "Select text on one page to highlight it.",
            )),
        };
        match result {
            Ok(()) => {
                let doc = self.document.as_mut().unwrap();
                doc.set_edits(edits);
                doc.text.clear();
                self.editor.feedback("Highlight added");
                self.record(json!({"event":"highlight"}));
            }
            Err(error) => self.editor.feedback(error.message),
        }
        cx.notify();
    }

    pub(super) fn history(&mut self, redo: bool, cx: &mut Context<Self>) {
        if self.editor.blocked() {
            return;
        }
        let Some((_, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let changed = if redo { edits.redo() } else { edits.undo() };
        if changed {
            self.document.as_mut().unwrap().set_edits(edits);
            self.editor
                .feedback(if redo { "Edit restored" } else { "Edit undone" });
            self.record(json!({"event": if redo { "redo" } else { "undo" }}));
        } else {
            self.editor.feedback(if redo {
                "Nothing to redo"
            } else {
                "Nothing to undo"
            });
        }
        cx.notify();
    }

    pub(super) fn place_note(&mut self, cx: &mut Context<Self>) {
        if self.editor.blocked() || !self.editable() {
            return;
        }
        if self
            .document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .and_then(PilotEdit::note)
            .is_some()
        {
            self.editor
                .feedback("This pilot supports one note. Undo it to replace it.");
        } else {
            self.editor.feedback("Click the page to place a note");
            self.editor.placing = true;
        }
        cx.notify();
    }

    pub(super) fn note_pointer(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(draft) = &self.editor.draft {
            window.focus(&draft.field.focus_handle(cx), cx);
            return true;
        }
        if !self.editor.placing || self.editor.busy {
            return false;
        }
        let Some(doc) = &mut self.document else {
            return false;
        };
        let Some((number, point)) = doc.text.pdf_point(position) else {
            return true;
        };
        doc.text.clear();
        let field = cx.new(Field::note);
        window.focus(&field.focus_handle(cx), cx);
        self.editor.draft = Some(Draft {
            field,
            number,
            rect: note_rect(doc.pages[number - 1], point),
        });
        self.editor
            .feedback("Enter your note, then choose Add note.");
        self.record(json!({"event":"note-draft","page":number}));
        cx.notify();
        true
    }

    pub(super) fn cancel_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.busy {
            return;
        }
        if self.editor.draft.take().is_some() {
            self.editor.feedback("Note cancelled");
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    pub(super) fn commit_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.busy {
            return;
        }
        let Some(draft) = &self.editor.draft else {
            return;
        };
        let Some((doc, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let (id, number, rect) = (doc.id, draft.number, draft.rect);
        let page = doc.pages[number - 1];
        let field = draft.field.clone();
        let Some(text) = field.update(cx, Field::begin_commit) else {
            self.editor
                .feedback("Enter text and finish composing before adding the note.");
            window.focus(&field.focus_handle(cx), cx);
            cx.notify();
            return;
        };
        self.editor.busy = true;
        self.editor.feedback("Checking note…");
        let worker = cx.background_executor().spawn(async move {
            edits
                .free_text(number as u32 - 1, page, rect, 14., &text)
                .map(|_| edits)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = worker.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                let Some(doc) = viewer.document.as_mut().filter(|doc| doc.id == id) else {
                    return;
                };
                viewer.editor.busy = false;
                field.update(cx, |field, cx| field.finish_commit(result.is_ok(), cx));
                match result {
                    Ok(edits) => {
                        doc.set_edits(edits);
                        viewer.editor.draft = None;
                        viewer.editor.feedback("Note added");
                        window.focus(&viewer.focus, cx);
                        viewer.record(json!({"event":"note-added","page":number}));
                    }
                    Err(error) => {
                        viewer.editor.feedback(error.message);
                        window.focus(&field.focus_handle(cx), cx);
                        viewer.record(json!({"event":"note-refused","code":error.code}));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The `save` command: the edits into the current destination through the store. A document with no
    /// destination a plain Save may write (a protected signed original) goes to Save As.
    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        self.publish(None, cx);
    }

    /// The `save-as` command: a destination from the picker, which proposes the current name.
    pub(super) fn save_as(&mut self, cx: &mut Context<Self>) {
        if self.editor.blocked() {
            return;
        }
        let Some((_, edits)) = self.edit_snapshot() else {
            return;
        };
        if !edits.dirty() {
            self.editor.feedback("There are no pending edits to save.");
            cx.notify();
            return;
        }
        let source = edits.source();
        let directory = source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_owned();
        let name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let destination = cx.prompt_for_new_path(&directory, name.as_deref());
        self.editor.busy = true;
        self.editor.feedback("Choose where to save");
        let id = self.document.as_ref().map(|doc| doc.id);
        cx.spawn(async move |this, cx| {
            let choice = destination
                .await
                .map_err(|e| Error::new("dialog", e))
                .and_then(|value| value.map_err(|e| Error::new("dialog", e)));
            let _ = this.update(cx, |viewer, cx| {
                if viewer.document.as_ref().map(|doc| doc.id) != id {
                    return;
                }
                viewer.editor.busy = false;
                match choice {
                    Ok(Some(path)) => viewer.publish(Some(path), cx),
                    Ok(None) => {
                        viewer
                            .editor
                            .feedback("Save cancelled. Your edits are still open.");
                        viewer.record(json!({"event":"save-cancelled"}));
                    }
                    Err(error) => {
                        viewer.editor.feedback(error.message);
                        viewer.record(json!({"event":"save-refused","code":error.code}));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Saves on a worker, then reopens the destination with the same edit session.
    fn publish(&mut self, target: Option<std::path::PathBuf>, cx: &mut Context<Self>) {
        if self.editor.blocked() {
            return;
        }
        let Some((doc, mut edits)) = self.edit_snapshot() else {
            return;
        };
        if !edits.dirty() {
            self.editor.feedback("There are no pending edits to save.");
            cx.notify();
            return;
        }
        let (id, revision) = (doc.id, doc.revision.clone());
        self.editor.busy = true;
        self.editor.feedback("Saving");
        let save_as = target.is_some();
        // The session comes back either way: a refused publication can still have settled the edits
        // into the working revision (S2a), and the next Save must start from there.
        let work = cx.background_executor().spawn(async move {
            let result = edits.save(target.as_deref(), &revision).and_then(|saved| {
                let opened = Opened::open(edits.source(), None).map_err(|error| {
                    Error::new(
                        "reopen",
                        format!("The file was saved but could not reopen. Your edits are still open. {error}"),
                    )
                })?;
                Ok((opened, saved))
            });
            // A refusal after the working commit: show the working revision, which holds the edits.
            let working = result.is_err().then(|| edits.working()).flatten().and_then(|lease| {
                Opened::open(lease.path.clone(), None)
                    .ok()
                    .map(|opened| (opened, lease))
            });
            (edits, result, working)
        });
        cx.spawn(async move |this, cx| {
            let (edits, result, working) = work.await;
            let _ = this.update(cx, |viewer, cx| {
                if !viewer.document.as_ref().is_some_and(|doc| doc.id == id) {
                    return;
                }
                viewer.editor.busy = false;
                let result = match result {
                    Ok(done) => Ok((edits, done)),
                    Err(error) => {
                        if let Some((opened, lease)) = working {
                            let page = viewer.page;
                            viewer.close(cx);
                            viewer.next_document += 1;
                            viewer.opened(viewer.next_document, Ok(opened), cx);
                            viewer.page = page;
                        if let Some(doc) = &mut viewer.document {
                                doc.working = Some(lease);
                            }
                        }
                        if let Some(doc) = &mut viewer.document {
                            doc.set_edits(edits);
                        }
                        Err(error)
                    }
                };
                match result {
                    Ok((edits, (opened, saved))) => {
                        let page = viewer.page;
                        viewer.close(cx);
                        viewer.next_document += 1;
                        viewer.opened(viewer.next_document, Ok(opened), cx);
                        if let Some(doc) = &mut viewer.document {
                            doc.set_edits(edits);
                            viewer.page = page;
                        }
                        viewer.editor.feedback(match &saved {
                            Saved::Done => "Saved".to_owned(),
                            Saved::KeptOriginal(kept) => format!(
                                "Saved. Another program changed the file meanwhile; its version was kept as {}",
                                kept.file_name().unwrap_or_default().to_string_lossy()
                            ),
                            Saved::Unacknowledged => "Saved. Recording the save failed; it is checked again on the next start.".to_owned(),
                        });
                        viewer.record(json!({"event":"saved","saveAs":save_as,"page":page,
                            "kept": matches!(saved, Saved::KeptOriginal(_))}));
                    }
                    Err(error) if error.code == "save-as" && !save_as => {
                        viewer.record(json!({"event":"save-refused","code":error.code}));
                        viewer.save_as(cx);
                    }
                    Err(error) => {
                        viewer.editor.feedback(error.message);
                        viewer.record(json!({"event":"save-refused","code":error.code}));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn edit_header(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.editor.tools {
            return None;
        }
        let doc = self.document.as_ref()?;
        let edits = doc.edits.as_ref()?;
        let message = SharedString::from(self.editor.message.clone());
        let base = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .text_sm()
            .bg(rgb(0xe9e9e9))
            .border_b_1()
            .border_color(rgb(0xc8c8c8));
        let feedback = div()
            .id("edit-status")
            .role(Role::Status)
            .aria_label(message.clone())
            .min_w_0()
            .whitespace_normal()
            .child(message);
        if let Some(draft) = &self.editor.draft {
            let button = |label: &'static str, commit: bool, cx: &mut Context<Self>| {
                div()
                    .id(label)
                    .role(Role::Button)
                    .aria_label(label)
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0xb8b8b8))
                    .bg(rgb(0xffffff))
                    .cursor_pointer()
                    .child(label)
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        if commit {
                            viewer.commit_note(window, cx)
                        } else {
                            viewer.cancel_note(window, cx)
                        }
                    }))
            };
            return Some(
                base.py_2()
                    .child(draft.field.clone())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(format!("Note on page {}", draft.number))
                            .child(feedback)
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(button("Add note", true, cx))
                                    .child(button("Cancel", false, cx)),
                            ),
                    )
                    .into_any_element(),
            );
        }
        Some(
            base.min_h(px(TOOLBAR))
                .child(Self::button(
                    "read",
                    "Read",
                    "Return to reading",
                    cx,
                    |viewer, _| viewer.editor.reset_tools(),
                ))
                .child(Self::button(
                    "highlight",
                    "Highlight",
                    "Highlight selection",
                    cx,
                    Self::highlight,
                ))
                .child(Self::button(
                    "note",
                    "Note",
                    "Place a FreeText note",
                    cx,
                    Self::place_note,
                ))
                .child(Self::button(
                    "undo",
                    "Undo",
                    "Undo edit",
                    cx,
                    |viewer, cx| viewer.history(false, cx),
                ))
                .child(Self::button(
                    "redo",
                    "Redo",
                    "Redo edit",
                    cx,
                    |viewer, cx| viewer.history(true, cx),
                ))
                .child(Self::button(
                    "save",
                    "Save",
                    "Save the edits into this file",
                    cx,
                    Self::save,
                ))
                .child(Self::button(
                    "save-as",
                    "Save as",
                    "Save the edits to another file",
                    cx,
                    Self::save_as,
                ))
                .when(edits.dirty(), |bar| {
                    bar.child(div().text_color(rgb(0x744209)).child("Unsaved"))
                })
                .child(feedback)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_stays_in_the_actual_crop_even_on_a_tiny_page() {
        let page = PageBox {
            view_box: [5., 30., 200., 110.],
            user_unit: 1.,
            rotation: 90,
        };
        assert_eq!(note_rect(page, [195., 31.]), page.view_box);
        let page = PageBox {
            view_box: [-35., -47., 500., 660.],
            user_unit: 2.,
            rotation: 270,
        };
        assert_eq!(note_rect(page, [480., -46.]), [365., -47., 500., 1.]);
        assert_eq!(note_rect(page, [15., 460.]), [15., 412., 150., 460.]);
    }
}
