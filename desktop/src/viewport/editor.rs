//! The reader owns one document, one active draft and one pending user action.
//! Only the real engine decides if a FreeText appearance can be saved.
use super::{Document, Error, Opened, PageBox, PilotEdit, TOOLBAR, Viewer};
use crate::{
    field::Field,
    shell::{
        catalog::Command,
        commands::{Action, Focus},
        settings::Settings,
        theme::Theme,
    },
};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, Focusable, MouseButton, MouseDownEvent, Pixels, Point,
    PromptLevel, Role, SharedString, Window, div, prelude::*, px,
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

    pub(super) fn blocked(&self) -> bool {
        self.busy || self.composing()
    }

    pub(super) fn busy(&self) -> bool {
        self.busy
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

fn copy_name(source: &Path) -> String {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    if let Some((base, number)) = stem.rsplit_once(" - edited") {
        let previous = if number.is_empty() {
            Some(1)
        } else {
            number.strip_prefix(' ').and_then(|n| n.parse::<u32>().ok())
        };
        if let Some(next) = previous.and_then(|n| n.checked_add(1)) {
            return format!("{base} - edited {next}.pdf");
        }
    }
    format!("{stem} - edited.pdf")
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
        if self.editor.busy || cx.global::<crate::shell::settings::Settings>().saving {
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
        let strings = cx.global::<Settings>().active.strings.clone();
        let choice = window.prompt(
            PromptLevel::Warning,
            strings.text("tabs.confirmCloseWindowDirtyTitle"),
            Some(strings.text("tabs.confirmCloseWindowDirtyDescription")),
            &[
                strings.text("common.cancel"),
                strings.text("tabs.discardChanges"),
            ],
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
        self.editor.feedback("");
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

    pub(super) fn save_copy(&mut self, cx: &mut Context<Self>) {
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
        let grant = doc.grant.clone();
        let directory = edits
            .source()
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let destination = cx.prompt_for_new_path(directory, Some(&copy_name(edits.source())));
        self.editor.busy = true;
        self.editor.feedback("Choose a new file name");
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let choice = destination.await.map_err(|e| Error::new("dialog", e))
                .and_then(|value| value.map_err(|e| Error::new("dialog", e)));
            let result = match choice {
                Ok(Some(path)) => executor.spawn(async move {
                    grant.recheck()?;
                    edits.save_copy(&path, &revision)?;
                    let opened = Opened::open(path, None).map_err(|error| Error::new("reopen",
                        format!("The copy was saved but could not reopen. Your edits are still open. {error}")))?;
                    Ok(Some((edits, opened)))
                }).await,
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |viewer, cx| {
                if !viewer.document.as_ref().is_some_and(|doc| doc.id == id) { return; }
                viewer.editor.busy = false;
                match result {
                    Ok(Some((edits, opened))) => {
                        let page = viewer.page;
                        viewer.close(cx);
                        viewer.next_document += 1;
                        viewer.opened(viewer.next_document, Ok(opened), cx);
                        if let Some(doc) = &mut viewer.document {
                            doc.set_edits(edits);
                            viewer.page = page;
                        }
                        viewer.editor.feedback("Saved copy reopened");
                        viewer.record(json!({"event":"saved-copy","page":page}));
                    }
                    Ok(None) => viewer.editor.feedback("Save cancelled"),
                    Err(error) => {
                        viewer.editor.feedback(error.message);
                        viewer.record(json!({"event":"save-refused","code":error.code}));
                    }
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(super) fn edit_header(&self, focus: Focus, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.editor.tools {
            return None;
        }
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let labels = active.strings.clone();
        let message = if self.editor.composing() && self.editor.message.is_empty() {
            SharedString::from(labels.text("noteWindow.writeNote").to_owned())
        } else {
            SharedString::from(self.editor.message.clone())
        };
        let base = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .text_sm()
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border);
        let feedback = div()
            .id("edit-status")
            .role(Role::Status)
            .aria_label(message.clone())
            .min_w_0()
            .whitespace_normal()
            .child(message);
        if let Some(draft) = &self.editor.draft {
            let button = |key: &'static str, commit: bool, cx: &mut Context<Self>| {
                let label = SharedString::from(labels.text(key).to_owned());
                div()
                    .id(key)
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.overlay)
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
                            .child(format!(
                                "{} {}",
                                labels.text("annotations.page"),
                                draft.number
                            ))
                            .child(feedback)
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(button("annotations.createNotes", true, cx))
                                    .child(button("common.cancel", false, cx)),
                            ),
                    )
                    .into_any_element(),
            );
        }
        Some(
            base.min_h(px(TOOLBAR))
                .child(
                    div()
                        .id("return-reader")
                        .role(Role::Button)
                        .aria_label(labels.text("common.back").to_owned())
                        .cursor_pointer()
                        .px_2()
                        .child("←")
                        .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                            viewer.editor.reset_tools();
                            cx.notify();
                        })),
                )
                .children(
                    [
                        Action::Highlight,
                        Action::Reader(Command::QuickNote),
                        Action::Reader(Command::Undo),
                        Action::Reader(Command::Redo),
                        Action::Reader(Command::SaveAs),
                    ]
                    .into_iter()
                    .map(|action| self.edit_control(action, focus, cx)),
                )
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

    #[test]
    fn repeated_copies_keep_a_short_name() {
        for (source, next) in [
            ("book.pdf", "book - edited.pdf"),
            ("book - edited.pdf", "book - edited 2.pdf"),
            ("ܟܬܒܐ - edited 12.pdf", "ܟܬܒܐ - edited 13.pdf"),
            ("A - edited draft.pdf", "A - edited draft - edited.pdf"),
        ] {
            assert_eq!(copy_name(Path::new(source)), next);
        }
    }
}
