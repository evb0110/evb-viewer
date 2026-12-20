//! The reader owns one active draft and one pending user action; its document's edits belong to the
//! shared document every linked view shows (M14). Only the real engine decides if a FreeText appearance
//! can be saved.
use super::{Document, Error, PageBox, PilotEdit, TOOLBAR, Viewer};
use crate::{
    field::Field,
    pilot_edit::NoteDraft,
    shell::{
        catalog::Command,
        commands::{Action, Focus},
        settings::Settings,
        theme::Theme,
    },
};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, Focusable, MouseButton, MouseDownEvent, Pixels, Point,
    Role, SharedString, Window, div, prelude::*, px,
};
use serde_json::json;
use std::path::Path;

struct Draft {
    field: Entity<Field>,
    _changes: gpui::Subscription,
    note: NoteDraft,
}

#[derive(Default)]
pub(super) struct Editor {
    tools: bool,
    placing: bool,
    draft: Option<Draft>,
    busy: bool,
    message: String,
    /// The annotation the next Delete, arrow key or carry acts on.
    selected: Option<String>,
    /// A pointer carrying the selected annotation.
    pub(super) carry: Option<super::annotations::Carry>,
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

    pub(super) fn select(&mut self, id: Option<String>) {
        if id.is_none() {
            self.carry = None;
        }
        self.selected = id;
    }

    pub(super) fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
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

    /// The note being written, for a crash checkpoint or a tab move.
    pub(super) fn note_draft(&self, cx: &gpui::App) -> Option<NoteDraft> {
        let draft = self.draft.as_ref()?;
        let mut note = draft.note.clone();
        note.text = draft.field.read(cx).text().to_owned();
        Some(note)
    }

    pub(super) fn draft_focus(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        self.draft
            .as_ref()
            .map(|draft| draft.field.focus_handle(cx))
    }

    pub(super) fn restore_note(&mut self, note: NoteDraft, cx: &mut Context<Viewer>) {
        self.tools = true;
        let field = cx.new(|cx| Field::note_with(&note.text, cx));
        self.draft = Some(Draft::new(field, note, cx));
    }
}

impl Draft {
    fn new(field: Entity<Field>, note: NoteDraft, cx: &mut Context<Viewer>) -> Self {
        let changes = cx.observe(&field, |viewer, _, cx| viewer.sync_note(cx));
        Self {
            field,
            note,
            _changes: changes,
        }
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
    /// Editing starts once the bytes' annotations are in the history.
    pub(super) fn editable(&self) -> bool {
        self.document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .is_some_and(PilotEdit::ready)
    }

    fn edit_snapshot(&self) -> Option<(&Document, PilotEdit)> {
        let document = self.document.as_ref()?;
        Some((document, document.edits.clone()?))
    }

    /// The edits after a change in this view: the shared document takes them, and every view shows them.
    pub(super) fn commit_edits(&mut self, edits: PilotEdit, cx: &mut Context<Self>) {
        // What the view shows changes: the next settled frame is a new rest.
        self.rested = false;
        if let Some(document) = &mut self.document {
            document.set_edits(edits.clone());
        }
        if let Some(shared) = self.shared().cloned() {
            shared.update(cx, |shared, cx| shared.set_edits(&self.tab.id, edits, cx));
        }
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
                self.commit_edits(edits, cx);
                self.document.as_mut().unwrap().text.clear();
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
            self.commit_edits(edits, cx);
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
        self.editor.feedback("Click the page to place a note");
        self.editor.placing = true;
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
        let page = doc.pages[number - 1];
        let note = match NoteDraft::new(number as u32 - 1, page, note_rect(page, point), 14.) {
            Ok(note) => note,
            Err(error) => {
                self.editor.feedback(error.message);
                cx.notify();
                return true;
            }
        };
        doc.text.clear();
        let field = cx.new(Field::note);
        window.focus(&field.focus_handle(cx), cx);
        self.editor.draft = Some(Draft::new(field, note, cx));
        self.sync_note(cx);
        self.editor.feedback("");
        self.record(json!({"event":"note-draft","page":number}));
        cx.notify();
        true
    }

    pub(super) fn sync_note(&self, cx: &mut Context<Self>) {
        if let Some(shared) = self.shared() {
            let note = self.editor.note_draft(cx);
            shared.update(cx, |shared, cx| shared.set_note(&self.tab.id, note, cx));
        }
    }

    pub(super) fn cancel_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.busy {
            return;
        }
        if self.editor.draft.take().is_some() {
            self.sync_note(cx);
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
        let Some(doc) = self.document.as_ref().filter(|doc| doc.edits.is_some()) else {
            return;
        };
        let mut note = draft.note.clone();
        let (id, number) = (doc.id, note.page());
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
            note.text = text;
            PilotEdit::prepare_note(note, page)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = worker.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                let Some(doc) = viewer.document.as_mut().filter(|doc| doc.id == id) else {
                    return;
                };
                viewer.editor.busy = false;
                // The note joins the history the document holds now, which a linked view may have changed.
                let result = result.and_then(|note| {
                    let mut edits = doc.edits.clone().expect("an editable document");
                    edits.accept_note(note).map(|()| edits)
                });
                field.update(cx, |field, cx| field.finish_commit(result.is_ok(), cx));
                match result {
                    Ok(edits) => {
                        viewer.commit_edits(edits, cx);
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

    /// Saves on a worker through the shared document: the edits are frozen here, and the Save settles
    /// against the history as it is when it ends. Every view of the document then reopens the bytes that
    /// hold the edits, at the place it shows.
    fn publish(&mut self, target: Option<std::path::PathBuf>, cx: &mut Context<Self>) {
        if self.editor.blocked() {
            return;
        }
        let Some((doc, edits)) = self.edit_snapshot() else {
            return;
        };
        if !edits.dirty() {
            self.editor.feedback("There are no pending edits to save.");
            cx.notify();
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (id, revision) = (doc.id, doc.revision.clone());
        let pages: std::sync::Arc<[PageBox]> = doc.pages.as_slice().into();
        let save_as = target.is_some();
        let ticket = shared.update(cx, |shared, cx| {
            shared.begin_save(target.as_deref(), &revision, pages, cx)
        });
        let ticket = match ticket {
            None => {
                self.editor.feedback("Saving");
                cx.notify();
                return;
            }
            Some(Err(error)) => {
                self.editor.feedback(error.message);
                cx.notify();
                return;
            }
            Some(Ok(ticket)) => ticket,
        };
        self.editor.busy = true;
        self.editor.feedback("Saving");
        let work = cx.background_executor().spawn(async move { ticket.run() });
        cx.spawn(async move |this, cx| {
            let done = work.await;
            let result = shared.update(cx, |shared, cx| shared.finish_save(done, cx));
            let _ = this.update(cx, |viewer, cx| {
                viewer.editor.busy = false;
                if !viewer.document.as_ref().is_some_and(|doc| doc.id == id) {
                    return;
                }
                let page = viewer.page;
                match result {
                    Ok(message) => {
                        viewer.record(json!({"event":"saved","saveAs":save_as,"page":page,
                            "kept": message.contains("was kept")}));
                        viewer.editor.feedback(message);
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
                                draft.note.page()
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
                        Action::DeleteAnnotation,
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
}
