//! Reader-facing effects. Every entry point goes through dispatch with its
//! original document target, including a menu left open during a save.
use super::{Opened, PilotEdit, Source, Status, Viewer, Zoom, step_zoom};
use crate::{
    application::{self, update},
    field::Field,
    shell::{
        self,
        catalog::Command,
        commands::{Action, Focus, Origin},
        settings::{LABELS, Settings, ZOOMS},
    },
};
use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Focusable, KeyDownEvent, PathPromptOptions,
    Window, prelude::*,
};
use serde_json::json;
use std::path::PathBuf;

mod view;

enum Panel {
    Commands {
        actions: Vec<Action>,
        target: Option<u64>,
    },
    Settings,
    Updates,
    ConfirmClose {
        target: u64,
        whole_window: bool,
    },
    Page(Entity<Field>),
}

struct Dialog {
    panel: Panel,
    previous: FocusHandle,
    selected: usize,
    scroll: gpui::ScrollHandle,
}

pub(super) struct Controls {
    modal: FocusHandle,
    dialog: Option<Dialog>,
    picker: bool,
    error: Option<(&'static str, Option<PathBuf>)>,
}

impl Controls {
    pub(super) fn entering_page(&self) -> bool {
        matches!(self.dialog.as_ref().map(|d| &d.panel), Some(Panel::Page(_)))
    }

    pub(super) fn new(cx: &App) -> Self {
        Self {
            modal: cx.focus_handle(),
            dialog: None,
            picker: false,
            error: None,
        }
    }
}

impl Viewer {
    pub(crate) fn displays(&self, opened: &Opened) -> bool {
        self.document
            .as_ref()
            .is_some_and(|doc| doc.grant.same_document(&opened.grant))
    }

    pub(crate) fn can_restart(&self) -> bool {
        self.document.is_none()
            && matches!(self.status, Status::Empty)
            && !self.controls.picker
            && !self.editor.busy()
            && !self.editor.composing()
            && self
                .controls
                .dialog
                .as_ref()
                .is_none_or(|dialog| matches!(dialog.panel, Panel::Updates))
    }

    pub(crate) fn vacant(&self) -> bool {
        self.document.is_none() && !self.controls.picker && self.controls.dialog.is_none()
    }

    pub(crate) fn accept(&mut self, opened: Opened, cx: &mut Context<Self>) {
        self.defaults(cx);
        self.scroll = Default::default();
        self.rotation = 0;
        self.entry.clear();
        self.next_document += 1;
        self.options.file = Some(opened.path.clone());
        self.opened(self.next_document, Ok(opened), cx);
    }

    pub(crate) fn open_error(
        &mut self,
        key: &'static str,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.controls.error = Some((key, path));
        self.record(json!({"event":"open-failed","error":key}));
        cx.notify();
    }

    pub(super) fn defaults(&mut self, cx: &App) {
        let active = &cx.global::<Settings>().active;
        self.continuous = active.continuous;
        self.zoom = match ZOOMS[active.zoom] {
            "fit-height" => Zoom::FitHeight,
            "100" => Zoom::Manual(1.0),
            "125" => Zoom::Manual(1.25),
            "150" => Zoom::Manual(1.5),
            _ => Zoom::FitWidth,
        };
    }

    fn clear_error(&mut self, cx: &mut Context<Self>) {
        self.controls.error = None;
        if matches!(self.status, Status::Failed(_)) {
            self.status = Status::Empty;
        }
        cx.notify();
    }

    pub(super) fn accepts_input(&self) -> bool {
        !self.editor.busy() && !self.controls.picker && self.controls.dialog.is_none()
    }

    fn focus_state(&self, window: &Window) -> Focus {
        let document = self.document.as_ref();
        let edits = document.and_then(|doc| doc.edits.as_ref());
        Focus {
            document: document.map(|doc| doc.id),
            pdf: document.is_some_and(|doc| matches!(doc.source, Source::Pdf(_))),
            editable: self.editable(),
            has_selection: document.is_some_and(|doc| !doc.text.selected().is_empty()),
            dirty: edits.is_some_and(PilotEdit::dirty),
            undo: edits.is_some_and(PilotEdit::can_undo),
            redo: edits.is_some_and(PilotEdit::can_redo),
            composing: self.editor.composing(),
            busy: self.editor.busy()
                || self.controls.picker
                || matches!(self.status, Status::Opening),
            modal: self.controls.dialog.is_some(),
            fullscreen: shell::fullscreen(window),
            continuous: self.continuous,
            fit_width: self.zoom == Zoom::FitWidth,
            fit_height: self.zoom == Zoom::FitHeight,
            hand: self.hand,
            facing: self.view_mode != crate::layout::ViewMode::Single,
            zoom_area: self.area_armed,
        }
    }

    pub(super) fn may_close(
        &mut self,
        whole_window: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !update::accepting(cx) || !self.accepts_input() || cx.global::<Settings>().saving {
            return false;
        }
        let Some(document) = &self.document else {
            return true;
        };
        if !self.editor.composing() && !document.edits.as_ref().is_some_and(PilotEdit::dirty) {
            return true;
        }
        // Use the same keyboard and focus owner as Settings. GPUI's fallback
        // prompt on Linux requires a click even to cancel a window close.
        self.show_panel(
            Panel::ConfirmClose {
                target: document.id,
                whole_window,
            },
            window,
            cx,
        );
        false
    }

    fn show_panel(&mut self, panel: Panel, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx).unwrap_or_else(|| self.focus.clone());
        let focus = match &panel {
            Panel::Page(field) => field.focus_handle(cx),
            _ => self.controls.modal.clone(),
        };
        self.controls.dialog = Some(Dialog {
            panel,
            previous,
            selected: 0,
            scroll: gpui::ScrollHandle::new(),
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.controls.dialog.take() {
            window.focus(&dialog.previous, cx);
            cx.notify();
        }
    }

    pub(super) fn commit_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog {
            panel: Panel::Page(field),
            ..
        }) = &self.controls.dialog
        else {
            return;
        };
        if let Some(page) = self.entry_target(field.read(cx)) {
            self.jump(page);
            self.dismiss(window, cx);
        }
    }

    /// A15: the page a typed printed label or ordinal names, if it exists.
    pub(super) fn entry_target(&self, field: &Field) -> Option<usize> {
        let labels = self.document.as_ref().map(|doc| &doc.labels)?;
        labels.find(field.entry()?, self.pages().len())
    }

    /// The current page as the toolbar and the page field show it: the
    /// printed label when the document has labels.
    pub(super) fn page_text(&self) -> String {
        self.document
            .as_ref()
            .and_then(|doc| doc.labels.label(self.page))
            .unwrap_or_else(|| self.page.to_string())
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        self.controls.picker = true;
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("toolbar.openPdf")
                    .to_owned()
                    .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = response.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.controls.picker = false;
                if let Some(previous) = previous {
                    window.focus(&previous, cx);
                }
                match outcome {
                    Ok(Ok(Some(paths))) => application::submit(paths, cx),
                    Ok(Ok(None)) => {}
                    _ => viewer.open_error("errors.file.open", None, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn platform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.document.as_ref().map(|doc| doc.id);
        self.dispatch(action, Origin::Platform, target, window, cx);
    }

    fn dispatch(
        &mut self,
        action: Action,
        source: Origin,
        target: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Action::*;
        use Command::*;
        if !update::accepting(cx) && !matches!(action, Reader(Settings)) {
            return;
        }
        let focus = self.focus_state(window);
        let state = action.state(focus);
        if !state.enabled || state.target != target {
            return;
        }
        self.input(
            "command",
            json!({"id":action.descriptor().0,"source":format!("{source:?}")}),
        );
        let centre = self.centre();
        match action {
            Reader(OpenFile) => self.choose(window, cx),
            Reader(Settings) => self.show_panel(Panel::Settings, window, cx),
            Reader(Fullscreen) => shell::toggle_fullscreen(window),
            Reader(PageNavigation) => {
                self.entry.clear();
                let text = self.page_text();
                let page = cx.new(|cx| Field::page(text, cx));
                self.show_panel(Panel::Page(page), window, cx);
            }
            Reader(ContinuousScroll) => self.set_continuous(!self.continuous),
            Reader(ViewMode) => {
                use crate::layout::ViewMode::*;
                self.set_view_mode(match self.view_mode {
                    Single => Facing,
                    Facing => FacingFirstSingle,
                    FacingFirstSingle => Single,
                })
            }
            Reader(DragMode) => {
                self.hand = !self.hand;
                self.drag = None;
            }
            ZoomToArea => self.area_armed = !self.area_armed,
            Reader(Zoom) | ZoomOut => {
                let delta = if action == ZoomOut { -1 } else { 1 };
                self.zoom_to(
                    super::Zoom::Manual(step_zoom(self.scale(self.viewport), delta)),
                    centre,
                );
            }
            Reader(ActualSize) => self.zoom_to(super::Zoom::Manual(1.0), centre),
            Reader(FitWidth) => self.zoom_to(super::Zoom::FitWidth, centre),
            Reader(FitHeight) => self.zoom_to(super::Zoom::FitHeight, centre),
            RotateLeft => self.rotate(3),
            RotateRight => self.rotate(1),
            Reader(QuickNote) => self.place_note(cx),
            Highlight => self.highlight(cx),
            Reader(Undo | Redo) => self.history(action == Reader(Redo), cx),
            Reader(Save) => self.save(cx),
            Reader(SaveAs) => self.save_as(cx),
            Edit => self.editor.show(),
            Copy => {
                if let Some(document) = &self.document {
                    let text = document.text.copy_text();
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
            }
            Menu => {
                let actions = Command::ALL
                    .iter()
                    .copied()
                    .map(Reader)
                    .chain([
                        ZoomOut,
                        ZoomToArea,
                        RotateLeft,
                        RotateRight,
                        Copy,
                        Highlight,
                        Edit,
                        Close,
                    ])
                    .filter(|item| item.state(focus).enabled)
                    .collect();
                self.show_panel(Panel::Commands { actions, target }, window, cx);
            }
            Close => {
                if self.may_close(false, window, cx) {
                    if self.document.is_some() {
                        self.close(cx);
                        window.focus(&self.focus, cx);
                    } else {
                        window.remove_window();
                    }
                }
            }
            Reader(_) => return,
        }
        cx.notify();
    }

    fn activate_row(
        &mut self,
        index: usize,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &mut self.controls.dialog else {
            return;
        };
        dialog.selected = index;
        match &dialog.panel {
            Panel::Settings if index == LABELS.len() - 1 && update::supported(cx) => {
                dialog.panel = Panel::Updates;
                dialog.selected = 0;
                dialog.scroll = Default::default();
            }
            Panel::Settings if index >= LABELS.len() - 1 => self.dismiss(window, cx),
            Panel::Settings if update::accepting(cx) => Settings::change(index, delta, cx),
            Panel::Settings => return,
            Panel::Updates => {
                if let Some(command) = update::Command::ALL.get(index) {
                    update::perform(*command, cx);
                } else {
                    self.dismiss(window, cx);
                }
            }
            Panel::Page(_) => self.commit_page(window, cx),
            Panel::ConfirmClose {
                target,
                whole_window,
            } => {
                let discard =
                    index == 1 && self.document.as_ref().is_some_and(|doc| doc.id == *target);
                let whole_window = *whole_window;
                self.dismiss(window, cx);
                if discard {
                    self.close(cx);
                    if whole_window {
                        window.remove_window();
                    } else {
                        window.focus(&self.focus, cx);
                    }
                }
            }
            Panel::Commands { actions, target } => {
                let Some(&action) = actions.get(index) else {
                    return;
                };
                let target = *target;
                self.dismiss(window, cx);
                self.dispatch(action, Origin::Menu, target, window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn shell_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        if let Some(dialog) = &mut self.controls.dialog {
            let len = match &dialog.panel {
                Panel::Settings => LABELS.len() + usize::from(update::supported(cx)),
                Panel::Updates => update::Command::ALL.len() + 1,
                Panel::ConfirmClose { .. } => 2,
                Panel::Commands { actions, .. } => actions.len(),
                Panel::Page(_) => return true,
            };
            let selected = dialog.selected;
            match key {
                "escape" => self.dismiss(window, cx),
                "tab" | "down" | "up" if len > 0 => {
                    let back = key == "up" || (key == "tab" && m.shift);
                    dialog.selected = if back {
                        (selected + len - 1) % len
                    } else {
                        (selected + 1) % len
                    };
                    dialog.scroll.scroll_to_item(dialog.selected);
                    cx.notify();
                }
                "left" | "right"
                    if matches!(dialog.panel, Panel::Settings) && selected + 1 < LABELS.len() =>
                {
                    self.activate_row(selected, if key == "left" { -1 } else { 1 }, window, cx)
                }
                "space" | "enter" if !event.is_held => self.activate_row(selected, 1, window, cx),
                _ => {}
            }
            return true;
        }
        if let Some(action) = Action::shortcut(event) {
            if self.editor.composing()
                && !matches!(
                    action,
                    Action::Reader(Command::Settings | Command::OpenFile | Command::Fullscreen)
                        | Action::Menu
                        | Action::Close
                )
            {
                return false;
            }
            let target = self.document.as_ref().map(|doc| doc.id);
            self.dispatch(action, Origin::Keyboard, target, window, cx);
            return true;
        }
        if key == "escape" && !m.modified() {
            if self.controls.error.is_some() || matches!(self.status, Status::Failed(_)) {
                self.clear_error(cx);
                return true;
            }
            if application::pending(cx) != 0 {
                application::cancel(cx);
                return true;
            }
        }
        false
    }
}
