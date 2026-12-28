//! Signed, protected and damaged inputs in a view (M18), after `DocumentPasswordDialog.vue`,
//! `UnencryptedSaveDialog.vue` and `preparePdf`. A PDF whose open fails as `encrypted` asks for its
//! password and opens as its decrypted copy; one that fails as `corrupt-xref` opens as its repaired
//! copy. Cancelling the password question is not a failure of the file: it says nothing and leaves the
//! view empty. The typed password lives in a `Secret`: the field shows a dot per character, and
//! neither the log nor the agent snapshot ever sees it.
use super::{AfterOcr, Dialog, Panel, Status, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::{
    application::grant::Grant,
    field::{CancelPassword, CommitPassword, Field},
    jobs::files,
    pilot_edit::{MAX_PASSWORD_BYTES, PilotEdit, Secret, Unlock, opens_prepared},
    shell::{settings::Settings, theme::Theme},
    store::witness,
    ui::{self, tokens},
    viewport::{Error, TabEvent},
    workspace::{
        document::{self, FailedSave, SaveFailure, SaveKind, SharedDocument},
        session::Session,
    },
};
use gpui::{
    AnyElement, App, Context, Entity, Focusable, FontWeight, KeyDownEvent, ScrollHandle,
    Subscription, Window, div, prelude::*, px,
};
use serde_json::json;
use std::path::PathBuf;

const FIELD: usize = 0;
const CANCEL: usize = 1;
const OPEN: usize = 2;

pub(in crate::viewport) struct PasswordDialog {
    path: PathBuf,
    field: Entity<Field>,
    /// Keeps the field and the buttons below it in sight in a short window.
    scroll: ScrollHandle,
    /// The last password was not accepted.
    incorrect: bool,
    /// The engine is trying the password: the field and Open take no input meanwhile,
    /// while Cancel and Escape remain active to abort the attempt (deliberate improvement
    /// over Stable).
    pub(super) checking: bool,
    _observe: Subscription,
    _on_focus: Subscription,
}

impl PasswordDialog {
    fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Viewer>) -> Self {
        let label = text(cx, "errors.file.passwordPromptLabel");
        let field = cx.new(|cx| Field::password(label, cx));
        let focus = field.focus_handle(cx);
        let observe = cx.observe(&field, |viewer, field, cx| {
            let has_text = !field.read(cx).text().is_empty();
            if has_text && let Some(dialog) = viewer.password_dialog() {
                dialog.incorrect = false;
            }
            cx.notify();
        });
        let on_focus = cx.on_focus(&focus, window, |viewer, _, cx| {
            if let Some(dialog) = &mut viewer.controls.dialog
                && matches!(dialog.panel, Panel::Password(_))
                && dialog.selected != FIELD
            {
                dialog.selected = FIELD;
                cx.notify();
            }
        });
        let scroll = ScrollHandle::new();
        scroll.scroll_to_item(ui::dialog::FOOTER);
        Self {
            path,
            field,
            scroll,
            incorrect: false,
            checking: false,
            _observe: observe,
            _on_focus: on_focus,
        }
    }
}

/// The Save that waits for the answer to the unprotected-save notice.
#[derive(Clone, Debug)]
pub(in crate::viewport) enum Saving {
    Save,
    SaveAs,
    /// A copy in a folder that the reader picks (`save_new_copy`), in place of the attempt that failed.
    NewCopy(Option<SaveFailure>),
    Repair,
    Retry(SaveFailure),
    /// Explicitly named by the close dialog after a failed copy.
    Original(PathBuf),
    /// A Save As whose file is already picked.
    Picked(FailedSave),
}

impl Saving {
    /// The chooser of the copy that `failed`: a folder for one under a name of its own, else a name.
    pub(super) fn another_copy(failed: Option<SaveFailure>) -> Self {
        match failed {
            Some(failed) if failed.kind == SaveKind::NewCopy => Self::NewCopy(Some(failed)),
            _ => Self::SaveAs,
        }
    }

    pub(in crate::viewport) fn current(&self, viewer: &Viewer, cx: &Context<Viewer>) -> bool {
        match self {
            Self::Save if viewer.controls.closing.is_some() => !viewer
                .shared()
                .is_some_and(|doc| doc.read(cx).unresolved_copy),
            Self::Original(path) => viewer.saved_path(cx) == Some(path.as_path()),
            Self::Retry(failure) => {
                viewer
                    .shared()
                    .is_some_and(|shared| shared.read(cx).failed_save == Some(*failure))
                    && viewer
                        .document
                        .as_ref()
                        .is_some_and(|doc| failure.owner == Some((cx.entity_id(), doc.id)))
            }
            // Its own chooser, also one that was closed again, leaves the attempt as it is. An attempt belongs
            // to one document.
            Self::NewCopy(Some(failure)) => viewer.shared().is_some_and(|shared| {
                let last = shared.read(cx).failed_save;
                last.is_some_and(|last| last.is_attempt(failure))
            }),
            _ => true,
        }
    }
}

type CopyAnswer = Box<dyn FnOnce(&mut Viewer, bool, &mut Window, &mut Context<Viewer>)>;

enum PendingWrite {
    Save(Saving, Option<super::super::editor::SaveReceipt>),
    Copy(gpui::EntityId, CopyAnswer),
}

pub(in crate::viewport) struct UnprotectedDialog {
    pending: PendingWrite,
    /// The save writes another file, so there is no original to spare.
    copy: bool,
    dont_show: bool,
}

/// What the reader can choose in the unprotected-save question.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    DontAsk,
    Cancel,
    SaveCopy,
    Continue,
    Close,
}

impl UnprotectedDialog {
    /// The choices in Tab order.
    fn answers(&self) -> &'static [Answer] {
        use Answer::*;
        if self.copy {
            &[DontAsk, Cancel, Continue, Close]
        } else {
            &[DontAsk, Cancel, SaveCopy, Continue, Close]
        }
    }

    pub(super) fn len(&self) -> usize {
        self.answers().len()
    }

    fn index(&self, answer: Answer) -> usize {
        self.answers()
            .iter()
            .position(|&a| a == answer)
            .unwrap_or_default()
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl Viewer {
    /// The approved hunk of `opened()`: an open that failed because the PDF is protected or damaged
    /// goes on through its working copy. Not for a view of a document it already joins.
    pub(in crate::viewport) fn prepare_open(
        &mut self,
        error: &Error,
        cx: &mut Context<Self>,
    ) -> bool {
        if !opens_prepared(&error.code) || self.owner().is_some() {
            return false;
        }
        let Some(path) = self.options.file.clone() else {
            return false;
        };
        if error.code == "encrypted" {
            self.record(json!({"event": "protected"}));
            self.status = Status::Empty;
            // The password question needs the window: the workspace hands it back (`unlock`). Deferred,
            // since a startup open fails while the tab is built, before the workspace listens.
            let viewer = cx.entity();
            cx.defer(move |cx| viewer.update(cx, |_, cx| cx.emit(TabEvent::Unlock(path))));
        } else {
            self.repair_open(path, cx);
        }
        cx.notify();
        true
    }

    /// Opens `path` in this view; a protected or damaged PDF comes back through `prepare_open`.
    pub(crate) fn open_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.open(path, cx);
    }

    /// Opens the protected PDF at `path`: an open document of it is joined, else the engine tries it
    /// without a password, for restrictions alone, and asks for one when it needs it.
    pub(crate) fn unlock(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.status = Status::Opening;
        self.next_document += 1;
        let id = self.next_document;
        let file = path.clone();
        let grant = files::run(path.clone(), cx.background_executor(), move || {
            Grant::acquire(file).ok()
        });
        cx.spawn_in(window, async move |this, cx| {
            let grant = grant.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                if id != viewer.next_document {
                    return;
                }
                match grant.and_then(|grant| document::find_prepared(&grant, cx)) {
                    Some(shared) => viewer.join_prepared(shared, cx),
                    None => viewer.attempt(path, None, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn store(
        &mut self,
        path: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> Option<crate::store::Store> {
        let store = cx.global::<Session>().store.clone();
        if store.is_none() {
            // Without a profile there is no store to hold the working copy.
            self.status = Status::Empty;
            self.report_open_failure("errors.file.open", Some(path.to_owned()), cx);
            self.open_failed(cx);
        }
        store
    }

    fn attempt(
        &mut self,
        path: PathBuf,
        secret: Option<Secret>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.store(&path, cx) else {
            return;
        };
        self.next_document += 1;
        let id = self.next_document;
        let source = path.clone();
        let task = files::run(path.clone(), cx.background_executor(), move || {
            // The secret is wiped when this ends, whatever the engine said.
            let result = PilotEdit::unlock(&source, &store, secret.as_ref());
            (result, witness::path_fact(&source).ok().flatten())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.unlocked(id, path, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn unlocked(
        &mut self,
        id: u64,
        path: PathBuf,
        (result, now): (Result<Unlock, Error>, Option<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if id != self.next_document {
            // Cancelled or replaced meanwhile: its copy goes.
            if let Ok(Unlock::Opened(edits)) = result {
                let _ = edits.retire(true);
            }
            return;
        }
        match result {
            Ok(Unlock::Opened(edits)) => {
                self.record(json!({"event": "unlocked"}));
                self.close_password(window, cx);
                let shared = document::prepared(path, now.as_deref(), *edits, cx);
                self.join_prepared(shared, cx);
            }
            Ok(Unlock::NeedsPassword) => {
                self.status = Status::Empty;
                let retry_field = match self.password_dialog() {
                    Some(dialog) => {
                        dialog.incorrect = true;
                        dialog.checking = false;
                        dialog.scroll.scroll_to_item(ui::dialog::FOOTER);
                        let field = dialog.field.clone();
                        field.update(cx, |f, cx| {
                            f.set_disabled(false, None, cx);
                            f.clear_secret(window, cx);
                        });
                        Some(field)
                    }
                    None => None,
                };
                let retry = retry_field.is_some();
                self.record(json!({"event": "password-needed", "incorrect": retry}));
                cx.emit(TabEvent::PasswordQuestion);
                if let Some(field) = retry_field {
                    if let Some(dialog) = &mut self.controls.dialog {
                        dialog.selected = FIELD;
                    }
                    window.focus(&field.focus_handle(cx), cx);
                } else {
                    let dialog = PasswordDialog::new(path, window, cx);
                    let focus = dialog.field.focus_handle(cx);
                    self.show_panel(Panel::Password(dialog), window, cx);
                    crate::application::update::card_shown(cx);
                    window.focus(&focus, cx);
                }
            }
            Ok(Unlock::Unsupported) => {
                self.close_password(window, cx);
                self.record(json!({"event": "open-failed", "error": "unsupported-encryption"}));
                self.fail_prepared("errors.file.unsupportedEncryption", path, cx);
            }
            // The engine found no encryption the reader could not open: nothing to decrypt.
            Ok(Unlock::Plain) => {
                self.close_password(window, cx);
                self.record(json!({"event": "open-failed", "error": "not-encrypted"}));
                self.fail_prepared("errors.file.open", path, cx);
            }
            Err(error) => {
                self.close_password(window, cx);
                self.record(json!({"event": "open-failed", "error": error.code}));
                self.fail_prepared(
                    crate::application::open_error_key(&error.code, Some(&path)),
                    path,
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// `corrupt-xref`: the engine rebuilds the cross-reference table into a working copy, validates it
    /// and the view opens it. The source is not written.
    fn repair_open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(store) = self.store(&path, cx) else {
            return;
        };
        self.record(json!({"event": "repairing"}));
        self.status = Status::Opening;
        self.next_document += 1;
        let id = self.next_document;
        let source = path.clone();
        let task = files::run(path.clone(), cx.background_executor(), move || {
            let result = PilotEdit::repair_open(&source, &store);
            (result, witness::path_fact(&source).ok().flatten())
        });
        cx.spawn(async move |this, cx| {
            let (result, now) = task.await;
            let _ = this.update(cx, |viewer, cx| {
                if id != viewer.next_document {
                    if let Ok(edits) = result {
                        let _ = edits.retire(true);
                    }
                    return;
                }
                match result {
                    Ok(edits) => {
                        viewer.record(json!({"event": "repaired"}));
                        let shared = document::prepared(path, now.as_deref(), edits, cx);
                        viewer.join_prepared(shared, cx);
                    }
                    Err(error) => {
                        viewer.record(json!({"event": "open-failed", "error": error.code}));
                        viewer.fail_prepared(
                            crate::application::open_error_key(&error.code, Some(&path)),
                            path,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The view opens the working copy of `shared`, which it joins.
    fn join_prepared(&mut self, shared: gpui::Entity<SharedDocument>, cx: &mut Context<Self>) {
        // Let any document go first: closing an attached view would retire this one.
        self.close(cx);
        let path = shared.read(cx).view_path();
        self.set_owner(shared);
        self.open(path, cx);
    }

    fn fail_prepared(&mut self, key: &'static str, path: PathBuf, cx: &mut Context<Self>) {
        self.status = Status::Empty;
        self.report_open_failure(key, Some(path), cx);
        self.open_failed(cx);
    }

    pub(crate) fn waiting_for_password(&self) -> bool {
        matches!(&self.controls.dialog, Some(Dialog { panel: Panel::Password(password), .. }) if !password.checking)
    }

    pub(crate) fn has_password_dialog(&self) -> bool {
        matches!(
            &self.controls.dialog,
            Some(Dialog {
                panel: Panel::Password(_),
                ..
            })
        )
    }

    #[cfg(test)]
    pub(crate) fn show_password_for_test(
        &mut self,
        path: PathBuf,
        checking: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.unlocked(
            self.next_document,
            path,
            (Ok(Unlock::NeedsPassword), None),
            window,
            cx,
        );
        self.password_dialog().unwrap().checking = checking;
    }

    /// The answer to this view's password question: the engine decrypted the PDF.
    #[cfg(test)]
    pub(crate) fn unlock_for_test(
        &mut self,
        path: PathBuf,
        edits: PilotEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_document;
        let now = crate::store::witness::path_fact(&path).ok().flatten();
        let opened = Ok(Unlock::Opened(Box::new(edits)));
        self.unlocked(id, path, (opened, now), window, cx);
    }

    fn password_dialog(&mut self) -> Option<&mut PasswordDialog> {
        match &mut self.controls.dialog {
            Some(Dialog {
                panel: Panel::Password(dialog),
                ..
            }) => Some(dialog),
            _ => None,
        }
    }

    /// The open password question's own control: its field while it takes a password, else its buttons.
    pub(in crate::viewport) fn password_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        match &self.controls.dialog {
            Some(Dialog {
                panel: Panel::Password(dialog),
                focus,
                selected,
                ..
            }) => Some(if *selected == FIELD && !dialog.checking {
                dialog.field.focus_handle(cx)
            } else {
                focus.clone()
            }),
            _ => None,
        }
    }

    fn close_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.password_dialog().is_some()
            && let Some(dialog) = self.controls.dialog.take()
        {
            window.focus(&dialog.previous, cx);
        }
    }

    /// Escape, Cancel or a click outside: the reader chose not to open the file.
    pub(super) fn password_cancelled(&mut self, cx: &mut Context<Self>) {
        // A try still running belongs to nobody now.
        self.next_document += 1;
        self.status = Status::Empty;
        self.record(json!({"event": "open-cancelled"}));
        self.open_failed(cx);
    }

    /// The rows for the diagnostic log: never the password, only how long it is.
    pub(crate) fn password_rows(&self, cx: &App) -> Vec<String> {
        let Some(Dialog {
            panel: Panel::Password(dialog),
            ..
        }) = &self.controls.dialog
        else {
            return Vec::new();
        };
        let field = dialog.field.read(cx);
        let mut rows = vec![
            format!("field:{}", field.secret_chars()),
            "cancel".into(),
            "open".into(),
            format!("incorrect:{}", dialog.incorrect),
            format!("checking:{}", dialog.checking),
        ];
        if field.password_too_long() {
            rows.push("too-long:true".into());
        }
        rows
    }

    pub(super) fn password_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index == CANCEL {
            if self.password_dialog().is_some() {
                self.dismiss(window, cx);
                cx.notify();
            }
            return;
        }
        let Some(Dialog {
            panel: Panel::Password(dialog),
            focus,
            selected,
            ..
        }) = &mut self.controls.dialog
        else {
            return;
        };
        if dialog.checking {
            return;
        }
        match index {
            FIELD => {
                *selected = FIELD;
                let field_focus = dialog.field.focus_handle(cx);
                window.focus(&field_focus, cx);
                cx.notify();
            }
            OPEN if !dialog.field.read(cx).text().is_empty() => {
                dialog.checking = true;
                dialog.incorrect = false;
                let field = dialog.field.clone();
                let path = dialog.path.clone();
                let dialog_focus = focus.clone();
                *selected = CANCEL;
                let secret = field.update(cx, |f, cx| {
                    let secret = f.take_secret(window, cx);
                    f.set_disabled(true, None, cx);
                    secret
                });
                window.focus(&dialog_focus, cx);
                self.status = Status::Opening;
                cx.emit(TabEvent::PasswordQuestion);
                self.attempt(path, Some(secret), window, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    pub(crate) fn password_can_paste(&self) -> bool {
        matches!(
            &self.controls.dialog,
            Some(Dialog {
                panel: Panel::Password(dialog),
                selected: FIELD,
                ..
            }) if !dialog.checking
        )
    }

    pub(super) fn password_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(Dialog {
            panel: Panel::Password(dialog),
            selected,
            ..
        }) = &mut self.controls.dialog
        else {
            return false;
        };
        if dialog.checking || *selected != FIELD {
            return false;
        }
        let field = dialog.field.clone();
        field.update(cx, |f, cx| f.paste_from_clipboard(window, cx));
        if let Some(dialog) = self.password_dialog() {
            dialog.incorrect = false;
        }
        cx.notify();
        true
    }

    pub(super) fn password_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let Some(Dialog {
            panel: Panel::Password(dialog),
            focus,
            selected,
            ..
        }) = &mut self.controls.dialog
        else {
            return false;
        };
        let field_focus = dialog.field.focus_handle(cx);
        let field_focused = field_focus.is_focused(window);
        if dialog.checking {
            if key == "escape" && !m.modified() {
                self.dismiss(window, cx);
                cx.notify();
            } else if matches!(key, "enter" | "space")
                && !event.is_held
                && !m.modified()
                && *selected == CANCEL
            {
                self.password_row(CANCEL, window, cx);
            }
            return true;
        }
        let dialog_focus = focus.clone();
        let row = if field_focused { FIELD } else { *selected };
        match key {
            "escape" if !m.modified() => self.dismiss(window, cx),
            "tab" => {
                let next = if m.shift {
                    (row + 2) % 3
                } else {
                    (row + 1) % 3
                };
                *selected = next;
                if next == FIELD {
                    window.focus(&field_focus, cx);
                } else {
                    window.focus(&dialog_focus, cx);
                }
            }
            "down" | "up" | "left" | "right" if !field_focused => {
                let back = matches!(key, "up" | "left");
                let next = if back { (row + 2) % 3 } else { (row + 1) % 3 };
                *selected = next;
                if next == FIELD {
                    window.focus(&field_focus, cx);
                } else {
                    window.focus(&dialog_focus, cx);
                }
            }
            "enter" if !event.is_held && !field_focused => {
                let row = if row == FIELD { OPEN } else { row };
                self.password_row(row, window, cx)
            }
            "space" if !field_focused && row != FIELD && !event.is_held => {
                self.password_row(row, window, cx)
            }
            _ => return !field_focused,
        }
        cx.notify();
        true
    }

    /// Save, Save As or Repair PDF and Save, after the unprotected-save notice when the document asks
    /// for it (`unencryptedSaveNoticeGate`).
    pub(in crate::viewport) fn save_guarded(
        &mut self,
        saving: Saving,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_guarded_with_receipt(saving, None, window, cx);
    }

    pub(super) fn save_guarded_with_receipt(
        &mut self,
        saving: Saving,
        receipt: Option<super::super::editor::SaveReceipt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !saving.current(self, cx) || receipt.as_ref().is_some_and(|r| r.stale(self, cx)) {
            return self.settle_close(false, cx);
        }
        // A Save that goes to the picker writes a copy, unless the file picked was the document's own.
        let copy = self.shared().is_some_and(|shared| {
            let shared = shared.read(cx);
            let copies = |intent: &FailedSave| match intent {
                FailedSave::SaveAs { path, fact } => !shared.is_own_file(path, fact.as_deref()),
                FailedSave::NewCopy(_) => true,
                FailedSave::Save | FailedSave::Repair => false,
            };
            match &saving {
                Saving::SaveAs | Saving::NewCopy(_) => true,
                Saving::Repair | Saving::Original(_) | Saving::Retry(_) => false,
                Saving::Picked(intent) => copies(intent),
                Saving::Save => self.retained_output(),
            }
        });
        // A clean Save writes nothing, so it has nothing to warn about.
        let writes = self.shared().is_some_and(|shared| {
            let shared = shared.read(cx);
            !matches!(saving, Saving::Save) || shared.dirty() || shared.save_failed()
        });
        // The question before a close can have said already that this run stops. Where a file is picked,
        // `publish_with_receipt` asks once it is chosen, so a cancelled picker leaves the run alone.
        let picks = match saving {
            Saving::Save => self.save_picks_a_file(cx),
            Saving::SaveAs | Saving::NewCopy(_) | Saving::Picked(_) => true,
            Saving::Repair | Saving::Original(_) | Saving::Retry(_) => false,
        };
        if writes && !picks && self.save_stops_unnamed_ocr(cx) {
            self.controls.after_ocr = Some(AfterOcr::Save(saving, receipt));
            return self.show_stop_ocr(window, cx);
        }
        let asks = writes
            && self
                .shared()
                .is_some_and(|shared| shared.read(cx).asks_before_save(copy, cx));
        if !asks {
            return self.run_save(saving, receipt, cx);
        }
        self.question_before_write(PendingWrite::Save(saving, receipt), copy, window, cx);
    }

    pub(super) fn confirm_pdf_copy(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        resume: impl FnOnce(&mut Viewer, bool, &mut Window, &mut Context<Viewer>) + 'static,
    ) {
        let Some(doc) = self.shared() else { return };
        if doc.read(cx).asks_before_save(true, cx) {
            self.question_before_write(
                PendingWrite::Copy(doc.entity_id(), Box::new(resume)),
                true,
                window,
                cx,
            );
        } else {
            resume(self, true, window, cx);
        }
    }

    fn question_before_write(
        &mut self,
        pending: PendingWrite,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.record(json!({"event": "unprotected-notice"}));
        let dialog = UnprotectedDialog {
            pending,
            copy,
            dont_show: false,
        };
        let close = dialog.index(Answer::Close);
        self.show_panel(Panel::Unprotected(dialog), window, cx);
        self.controls.dialog.as_mut().unwrap().selected = close;
    }

    fn run_save(
        &mut self,
        saving: Saving,
        receipt: Option<super::super::editor::SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        // The questions above resume through the same guard. No asynchronous step remains between this
        // comparison and the write or its chooser.
        if !saving.current(self, cx) || receipt.as_ref().is_some_and(|r| r.stale(self, cx)) {
            return self.settle_close(false, cx);
        }
        match saving {
            Saving::Retry(failure) => match failure.kind {
                SaveKind::Save => self.save_with_receipt(receipt, cx),
                SaveKind::Repair => self.publish_with_receipt(FailedSave::Repair, receipt, cx),
                SaveKind::SaveAs => self.save_as_with_receipt(receipt, cx),
                SaveKind::NewCopy => self.save_new_copy(receipt, cx),
            },
            Saving::Original(_) => self.publish_with_receipt(FailedSave::Save, receipt, cx),
            Saving::Save => self.save_with_receipt(receipt, cx),
            Saving::SaveAs => self.save_as_with_receipt(receipt, cx),
            Saving::NewCopy(_) => self.save_new_copy(receipt, cx),
            // Repair PDF and Save (M18): the document's bytes, its pending edits included, rebuilt and
            // validated, then published to its destination like a Save. A copy that fails validation
            // writes nothing and says so.
            Saving::Repair => self.publish_with_receipt(FailedSave::Repair, receipt, cx),
            Saving::Picked(intent) => self.publish_with_receipt(intent, receipt, cx),
        }
    }

    /// The question for a Save As refused after its file was picked. The picker's answer arrives
    /// without a window, so this finds the one that shows the view.
    pub(in crate::viewport) fn ask_unprotected(
        &mut self,
        intent: FailedSave,
        mut receipt: Option<super::super::editor::SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        let viewer = cx.entity();
        cx.defer(move |cx| {
            let asked = cx.with_window(viewer.entity_id(), |window, cx| {
                viewer.update(cx, |viewer, cx| {
                    let saving = Saving::Picked(intent);
                    viewer.save_guarded_with_receipt(saving, receipt.take(), window, cx);
                });
            });
            // No window shows the view: nobody can answer, so nothing is written.
            if asked.is_none() {
                if let Some(receipt) = receipt.take() {
                    receipt.finish(Err(
                        "Saving here removes the PDF's password protection, and no window can ask about it."
                            .into(),
                    ));
                }
                viewer.update(cx, |viewer, cx| viewer.settle_close(false, cx));
            }
        });
    }

    pub(super) fn unprotected_rows(&self) -> Vec<String> {
        let Some(Dialog {
            panel: Panel::Unprotected(dialog),
            ..
        }) = &self.controls.dialog
        else {
            return Vec::new();
        };
        dialog
            .answers()
            .iter()
            .map(|answer| match answer {
                Answer::DontAsk => format!("dont-show:{}", dialog.dont_show),
                Answer::Cancel => "cancel".into(),
                Answer::SaveCopy => "save-copy".into(),
                Answer::Continue => "continue".into(),
                Answer::Close => "close".into(),
            })
            .collect()
    }

    pub(super) fn unprotected_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Dialog {
            panel: Panel::Unprotected(dialog),
            ..
        }) = &mut self.controls.dialog
        else {
            return;
        };
        match dialog.answers().get(index) {
            Some(Answer::DontAsk) => dialog.dont_show = !dialog.dont_show,
            Some(answer @ (Answer::SaveCopy | Answer::Continue)) => {
                let save_copy = *answer == Answer::SaveCopy;
                let copy = save_copy || dialog.copy;
                let Some(Dialog {
                    panel: Panel::Unprotected(notice),
                    previous,
                    ..
                }) = self.controls.dialog.take()
                else {
                    unreachable!()
                };
                if self.pane_visible {
                    window.focus(&previous, cx);
                }
                let current = match &notice.pending {
                    PendingWrite::Save(saving, _) => saving.current(self, cx),
                    PendingWrite::Copy(id, _) => {
                        self.shared().is_some_and(|doc| doc.entity_id() == *id)
                    }
                };
                if !current {
                    self.settle_close(false, cx);
                    cx.notify();
                    return;
                }
                let dont_show = notice.dont_show;
                // The acknowledgement belongs to this open of the document, not to its path.
                if let Some(shared) = self.shared().cloned() {
                    shared.update(cx, |shared, _| {
                        if copy {
                            shared.allow_unprotected_copy();
                        } else {
                            shared.allow_unprotected_save();
                        }
                    });
                }
                if dont_show {
                    Settings::suppress_unencrypted_notice(copy, cx);
                }
                self.record(
                    json!({"event": "unprotected-accepted", "dontShow": dont_show, "copy": copy}),
                );
                // OCR can have begun in another pane while this question was open.
                match notice.pending {
                    PendingWrite::Save(mut saving, receipt) => {
                        if save_copy && !matches!(saving, Saving::NewCopy(_)) {
                            saving = Saving::SaveAs;
                        }
                        self.save_guarded_with_receipt(saving, receipt, window, cx);
                    }
                    PendingWrite::Copy(_, resume) => resume(self, true, window, cx),
                }
            }
            _ => self.dismiss(window, cx),
        }
        cx.notify();
    }

    pub(super) fn unprotected_cancelled(
        &mut self,
        notice: UnprotectedDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let PendingWrite::Copy(id, resume) = notice.pending {
            if self.shared().is_some_and(|doc| doc.entity_id() == id) {
                resume(self, false, window, cx);
            }
            return;
        }
        self.record(json!({"event": "save-cancelled"}));
        self.settle_close(false, cx);
    }

    pub(super) fn protected_overlay(
        &self,
        dialog: &Dialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &dialog.panel {
            Panel::Password(password) => self.password_overlay(dialog, password, window, cx),
            Panel::Unprotected(notice) => self.unprotected_overlay(dialog, notice, window, cx),
            _ => div().into_any_element(),
        }
    }

    fn password_overlay(
        &self,
        dialog: &Dialog,
        password: &PasswordDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let pad = |value: f32| px(value * scale);
        let name = password
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let title = text(cx, "errors.file.passwordPromptTitle");
        let description =
            text(cx, "errors.file.passwordPromptDescription").replace("{name}", &name);
        let label = text(cx, "errors.file.passwordPromptLabel");
        let cancel = text(cx, "common.cancel");
        let open = text(cx, "errors.file.passwordPromptOpen");
        let entity = cx.entity();
        let press = |index: usize| {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| {
                    if let Some(dialog) = &mut viewer.controls.dialog {
                        dialog.selected = index;
                    }
                    viewer.activate_row(index, 1, window, cx)
                })
            }
        };
        let dismiss = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            }
        };

        // Stable reserves one line below the password field (`\u{00A0}`) so
        // showing or clearing the wrong-password message never shifts the footer.
        let too_long = password.field.read(cx).password_too_long();
        let error = if too_long {
            Some(
                text(cx, "errors.file.passwordPromptTooLong")
                    .replace("{limit}", &MAX_PASSWORD_BYTES.to_string()),
            )
        } else {
            password
                .incorrect
                .then(|| text(cx, "errors.file.passwordPromptIncorrect"))
        };
        let status_line = if let Some(err) = error {
            div()
                .id("password-error")
                .debug_selector(|| "password-error".into())
                .message(Voice::Alert, err.clone())
                .mt(pad(tokens::SPACE_3XL))
                .text_size(pad(tokens::FONT_SIZE_SM))
                .line_height(gpui::relative(tokens::LINE_HEIGHT_SM))
                .text_color(theme.error)
                .whitespace_normal()
                .child(err)
        } else {
            div()
                .id("password-help")
                .debug_selector(|| "password-help".into())
                .mt(pad(tokens::SPACE_3XL))
                .text_size(pad(tokens::FONT_SIZE_SM))
                .line_height(gpui::relative(tokens::LINE_HEIGHT_SM))
                .text_color(theme.muted)
                .child("\u{00A0}")
        };

        let body = div()
            .id("password-form")
            .flex()
            .flex_col()
            .gap(pad(tokens::SPACE_12XL))
            .on_action(cx.listener(|viewer, _: &CommitPassword, window, cx| {
                viewer.password_row(OPEN, window, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|viewer, _: &CancelPassword, window, cx| {
                viewer.dismiss(window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .text_size(pad(tokens::FONT_SIZE_SM))
                    .line_height(gpui::relative(tokens::LINE_HEIGHT_SM))
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(description),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(pad(tokens::FONT_SIZE_SM))
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_SM))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(label),
                    )
                    .child(
                        div()
                            .debug_selector(|| "password-field".into())
                            .mt(pad(tokens::SPACE_SM))
                            .child(
                                ui::text_field(&password.field, "password-input", "", cx)
                                    .disabled(password.checking)
                                    .invalid(too_long),
                            ),
                    )
                    .child(status_line),
            );

        let field_focused = password.field.focus_handle(cx).is_focused(window);
        let footer_selected = if field_focused {
            None
        } else {
            dialog.selected.checked_sub(1)
        };

        ui::Dialog::new(&dialog.focus, title)
            .close_ring(false)
            .keyboard(false)
            .selected(footer_selected)
            .on_dismiss(text(cx, "common.close"), dismiss)
            .body_scroll(&password.scroll)
            .child(body)
            .button(ui::DialogButton::ghost(cancel, press(CANCEL)))
            .button(ui::DialogButton::primary(open, press(OPEN)).disabled(password.checking))
            .into_any_element()
    }

    fn unprotected_overlay(
        &self,
        dialog: &Dialog,
        notice: &UnprotectedDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let pad = |value: f32| px(value * scale);
        let title = text(cx, "errors.save.unencryptedTitle");
        let description = text(cx, "errors.save.unencryptedDescription");
        let field_label = text(cx, "errors.save.unencryptedDontShowAgain");
        let cancel = text(cx, "common.cancel");
        let save_copy = text(cx, "errors.save.unencryptedSaveCopy");
        let action = text(cx, "errors.save.unencryptedContinue");
        let dont_ask = notice.index(Answer::DontAsk);
        let entity = cx.entity();
        let row = |index: usize| {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| {
                    if let Some(dialog) = &mut viewer.controls.dialog {
                        dialog.selected = index;
                    }
                    viewer.activate_row(index, 1, window, cx)
                })
            }
        };
        let checkbox_selected = dialog.selected == dont_ask
            && dialog.focus.is_focused(window)
            && window.last_input_was_keyboard();
        let checkbox = div()
            .id(("protected-row", dont_ask))
            .rounded(pad(tokens::CONTROL_RADIUS))
            .when(checkbox_selected, |el| {
                el.shadow(vec![
                    gpui::BoxShadow::new(px(0.), px(0.), theme.primary.opacity(0.25))
                        .spread_radius(pad(tokens::FOCUS_RING_WIDTH)),
                ])
            })
            .child(
                ui::Checkbox::new("unencrypted-save-dont-show-again", notice.dont_show)
                    .label(field_label)
                    .on_change({
                        let entity = entity.clone();
                        move |checked, _, cx| {
                            entity.update(cx, |viewer, cx| {
                                if let Some(dialog) = &mut viewer.controls.dialog {
                                    dialog.selected = dont_ask;
                                    if let Panel::Unprotected(notice) = &mut dialog.panel {
                                        notice.dont_show = checked;
                                    }
                                }
                                cx.notify();
                            })
                        }
                    }),
            );
        let dismiss = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            }
        };
        ui::Dialog::new(&dialog.focus, title)
            .close_ring(dialog.selected == notice.index(Answer::Close))
            .autofocus_close()
            .keyboard(false)
            // The buttons follow the checkbox, in the order of the answers.
            .selected(
                dialog
                    .selected
                    .checked_sub(1)
                    .filter(|&button| button + 2 < notice.len()),
            )
            .on_dismiss(text(cx, "common.close"), dismiss)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(pad(tokens::SPACE_12XL))
                    .child(
                        div()
                            .text_size(pad(tokens::FONT_SIZE_SM))
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_SM))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(description),
                    )
                    .child(checkbox),
            )
            .button(ui::DialogButton::ghost(
                cancel,
                row(notice.index(Answer::Cancel)),
            ))
            .when(!notice.copy, |el| {
                el.button(ui::DialogButton::ghost(
                    save_copy,
                    row(notice.index(Answer::SaveCopy)),
                ))
            })
            .button(ui::DialogButton::primary(
                action,
                row(notice.index(Answer::Continue)),
            ))
            .into_any_element()
    }
}

#[cfg(test)]
#[gpui::test]
fn open_refusals_keep_the_retry_path_and_select_the_localized_reason(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("open-refusals", cx);
    let failures = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let _events = cx.update(|_, cx| {
        let failures = failures.clone();
        cx.subscribe(&view, move |_, event: &TabEvent, _| {
            if let TabEvent::FileOpenFailed { key, path } = event {
                failures.borrow_mut().push((*key, path.clone()));
            }
        })
    });
    let expected = view.update(cx, |viewer, cx| {
        viewer.close(cx);
        [
            ("missing.pdf", "not-found", "errors.file.openNotFound"),
            (
                "locked.pdf",
                "permission-denied",
                "errors.file.openPermissionDenied",
            ),
            ("empty.pdf", "empty-pdf", "errors.file.emptyPdf"),
            ("none.pdf", "no-pages", "errors.file.noPages"),
            ("bad.pdf", "validation", "errors.file.invalid"),
            ("new.pdf", "revision", "errors.file.changedWhileOpening"),
            (
                "new.pdf",
                "stale-revision",
                "errors.file.changedWhileOpening",
            ),
            ("other.bin", "file-type", "errors.file.unsupportedFileType"),
            ("web.djvu", "not-djvu-html", "errors.file.notDjvuHtml"),
            ("renamed.djvu", "not-djvu-pdf", "errors.file.notDjvuPdf"),
            ("zip.djvu", "not-djvu-zip", "errors.file.notDjvuZip"),
            ("empty.djv", "not-djvu-empty", "errors.file.notDjvuEmpty"),
            ("other.djv", "not-djvu", "errors.file.notDjvu"),
            ("broken.djvu", "native-failure", "errors.file.invalidDjvu"),
            ("headless.djvu", "invalid-djvu", "errors.file.invalidDjvu"),
            (
                "parts.djvu",
                "component",
                "errors.file.djvuComponentsRequired",
            ),
            (
                "large.djvu",
                "djvu-raster-limit",
                "errors.file.djvuRasterLimit",
            ),
            ("missing-engine.pdf", "io", "errors.file.open"),
        ]
        .map(|(name, code, key)| {
            let path = dir.join(name);
            viewer.options.file = Some(path.clone());
            viewer.opened(
                viewer.next_document,
                Err(Error::new(code, "raw engine detail")),
                cx,
            );
            (key, path)
        })
    });
    cx.run_until_parked();
    assert_eq!(failures.borrow().as_slice(), expected);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[gpui::test]
fn password_dialog_opens_at_its_field_in_a_short_window(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("password-short", cx);
    cx.simulate_resize(gpui::size(px(455.), px(230.)));
    let path = dir.join(format!("{}.pdf", "a long name ".repeat(12)));
    view.update_in(cx, |viewer, window, cx| {
        let dialog = PasswordDialog::new(path, window, cx);
        viewer.show_panel(Panel::Password(dialog), window, cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let surface = cx.debug_bounds("dialog-surface").unwrap();
    for part in ["password-field", "dialog-button-1"] {
        let bounds = cx.debug_bounds(part).unwrap();
        assert!(
            bounds.top() >= surface.top() && bounds.bottom() <= surface.bottom(),
            "{part}: {bounds:?} in {surface:?}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[gpui::test]
fn password_dialog_escape_and_cancel_cancel_immediately_while_checking(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("password-cancel", cx);
    let path = dir.join("locked.pdf");

    // 1. Pressing Escape while `checking == true` must dismiss the dialog and
    // run `password_cancelled()` (advancing `next_document` and resetting status).
    view.update_in(cx, |viewer, window, cx| {
        viewer.close(cx);
        let gen_before = viewer.next_document;
        viewer.status = Status::Opening;
        let mut dialog = PasswordDialog::new(path.clone(), window, cx);
        dialog.checking = true;
        dialog
            .field
            .update(cx, |f, cx| f.set_disabled(true, None, cx));
        viewer.show_panel(Panel::Password(dialog), window, cx);
        let esc = KeyDownEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        assert!(viewer.password_key(&esc, window, cx));
        assert!(
            viewer.controls.dialog.is_none(),
            "Escape while checking must dismiss the password dialog"
        );
        assert!(matches!(viewer.status, Status::Empty));
        assert!(
            viewer.next_document > gen_before,
            "Escape while checking must invoke password_cancelled() and invalidate in-flight unlock"
        );
    });

    // 2. Clicking Cancel (row CANCEL) while `checking == true` must also dismiss
    // and invoke `password_cancelled()`, while typing/Open stay ignored while checking.
    view.update_in(cx, |viewer, window, cx| {
        let gen_before = viewer.next_document;
        viewer.status = Status::Opening;
        let mut dialog = PasswordDialog::new(path.clone(), window, cx);
        dialog.checking = true;
        dialog
            .field
            .update(cx, |f, cx| f.set_disabled(true, None, cx));
        viewer.show_panel(Panel::Password(dialog), window, cx);
        // Non-Escape keys and Open stay ignored while checking.
        let enter = KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        assert!(viewer.password_key(&enter, window, cx));
        viewer.password_row(OPEN, window, cx);
        assert!(viewer.controls.dialog.is_some());
        assert_eq!(viewer.next_document, gen_before);

        // Cancel dismisses immediately through `password_cancelled()`.
        viewer.password_row(CANCEL, window, cx);
        assert!(
            viewer.controls.dialog.is_none(),
            "Cancel while checking must dismiss the password dialog"
        );
        assert!(matches!(viewer.status, Status::Empty));
        assert!(
            viewer.next_document > gen_before,
            "Cancel while checking must invoke password_cancelled() and invalidate in-flight unlock"
        );
    });

    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[gpui::test]
fn password_field_masks_edits_blocks_copy_cut_and_keeps_footer_height_stable(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::EntityInputHandler as _;

    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("password-field-parity", cx);
    let path = dir.join("secret.pdf");

    // 1. Open via Unlock::NeedsPassword: focuses the masked field immediately.
    view.update_in(cx, |viewer, window, cx| {
        viewer.close(cx);
        let id = viewer.next_document;
        viewer.unlocked(
            id,
            path.clone(),
            (Ok(Unlock::NeedsPassword), None),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let field = cx.update(|_, cx| match &view.read(cx).controls.dialog {
        Some(Dialog {
            panel: Panel::Password(d),
            ..
        }) => d.field.clone(),
        _ => panic!("expected password dialog"),
    });
    assert!(
        cx.update(|window, cx| field.focus_handle(cx).is_focused(window)),
        "password field must receive initial focus"
    );

    // 2. Typing, caret movement, selection, paste, and blocked copy/cut.
    cx.simulate_input("ab");
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_keystrokes("left");
    cx.simulate_input("X");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| field.read(cx).text().to_owned()),
        "aXb",
        "caret left + insert must edit in the middle of the masked password"
    );
    // Select all + Copy/Cut must NOT leak password to clipboard or delete text.
    cx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("sentinel".to_owned()));
    });
    let (select_all, copy, cut, paste) = if cfg!(target_os = "macos") {
        ("cmd-a", "cmd-c", "cmd-x", "cmd-v")
    } else {
        ("ctrl-a", "ctrl-c", "ctrl-x", "ctrl-v")
    };
    cx.simulate_keystrokes(select_all);
    cx.simulate_keystrokes(copy);
    cx.simulate_keystrokes(cut);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text())),
        Some("sentinel".to_owned()),
        "copy and cut must never expose a password to the clipboard"
    );
    assert_eq!(
        cx.update(|_, cx| field.read(cx).text().to_owned()),
        "aXb",
        "cut must leave the password unchanged"
    );
    // text_for_range must never expose password bytes to platform/IME/accessibility queries.
    let ime_read = cx.update(|window, cx| {
        field.update(cx, |f, cx| {
            let mut actual = None;
            f.text_for_range(0..3, &mut actual, window, cx)
        })
    });
    assert_eq!(
        ime_read, None,
        "EntityInputHandler::text_for_range must never return password plaintext"
    );
    // Paste replaces selection and strips newlines.
    cx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            "pasted\r\npass\n".to_owned(),
        ));
    });
    cx.simulate_keystrokes(paste);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| field.read(cx).text().to_owned()),
        "pastedpass"
    );
    // Diagnostic rows expose only length, never plaintext.
    let rows = cx.update(|_, cx| view.read(cx).password_rows(cx));
    assert!(rows.iter().any(|r| r == "field:10"));
    assert!(
        !rows.iter().any(|r| r.contains("pastedpass")),
        "diagnostic rows must never contain password plaintext"
    );

    // 3. Layout stability: showing wrong-password error must NOT shift footer button Y!
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let cancel_before = cx.debug_bounds("dialog-button-0").unwrap();
    let open_before = cx.debug_bounds("dialog-button-1").unwrap();
    assert!(cx.debug_bounds("password-help").is_some());
    assert!(cx.debug_bounds("password-error").is_none());

    // Simulate wrong password returned by engine.
    view.update_in(cx, |viewer, window, cx| {
        let id = viewer.next_document;
        viewer.unlocked(
            id,
            path.clone(),
            (Ok(Unlock::NeedsPassword), None),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        cx.update(|_, cx| field.read(cx).text().is_empty()),
        "failed password check must clear and wipe the field"
    );
    assert!(
        cx.update(|window, cx| field.focus_handle(cx).is_focused(window)),
        "failed password check must return focus to the field"
    );
    assert!(cx.debug_bounds("password-error").is_some());
    let cancel_after = cx.debug_bounds("dialog-button-0").unwrap();
    let open_after = cx.debug_bounds("dialog-button-1").unwrap();
    assert_eq!(
        cancel_before.origin.y, cancel_after.origin.y,
        "wrong-password error must not shift the Cancel button"
    );
    assert_eq!(
        open_before.origin.y, open_after.origin.y,
        "wrong-password error must not shift the Open button"
    );

    // Typing again clears the incorrect error state.
    cx.simulate_input("z");
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("password-error").is_none());

    // 4. Tab cycles field -> Cancel -> Open -> field.
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).controls.dialog.as_ref().map(|d| d.selected)),
        Some(CANCEL)
    );
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).controls.dialog.as_ref().map(|d| d.selected)),
        Some(OPEN)
    );
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).controls.dialog.as_ref().map(|d| d.selected)),
        Some(FIELD)
    );
    assert!(cx.update(|window, cx| field.focus_handle(cx).is_focused(window)));

    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[gpui::test]
fn clean_protected_save_as_requires_confirmation_before_the_picker(cx: &mut gpui::TestAppContext) {
    use crate::shell::{
        catalog::Command,
        commands::{Action, Origin},
    };

    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("protected-save-as", cx);
    view.update_in(cx, |viewer, window, cx| {
        viewer.shared().unwrap().update(cx, |shared, _| {
            shared.protected = true;
        });
        viewer.save_guarded(Saving::Save, window, cx);
        assert!(viewer.unprotected_rows().is_empty());
    });
    for (choice, picker) in [(1, false), (2, true)] {
        view.update_in(cx, |viewer, window, cx| {
            viewer.run_action(Action::Reader(Command::SaveAs), Origin::Menu, window, cx);
            assert_eq!(
                viewer.unprotected_rows(),
                ["dont-show:false", "cancel", "continue", "close"]
            );
            viewer.activate_row(choice, 1, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.did_prompt_for_new_path(), picker);
    }
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    std::fs::remove_dir_all(dir).unwrap();
}

/// "Save a Copy…" must not become a silent permission to write over the protected original.
#[cfg(test)]
#[gpui::test]
fn a_protected_original_can_be_spared_by_saving_a_copy(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("protected-copy", cx);
    view.update_in(cx, |viewer, window, cx| {
        viewer
            .shared()
            .unwrap()
            .update(cx, |shared, _| shared.protected = true);
        viewer.save_guarded(Saving::Repair, window, cx);
        assert_eq!(
            viewer.unprotected_rows(),
            [
                "dont-show:false",
                "cancel",
                "save-copy",
                "continue",
                "close"
            ]
        );
        viewer.activate_row(2, 1, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path(), "Save a Copy asks where");
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();

    view.update_in(cx, |viewer, window, cx| {
        viewer.save_guarded(Saving::Repair, window, cx);
        assert!(
            viewer.controls.dialog.is_some(),
            "the original is still asked about after the copy was cancelled"
        );
        viewer.activate_row(1, 1, window, cx);
        // The answer for a copy holds for this open of the document.
        viewer.save_guarded(Saving::SaveAs, window, cx);
        assert!(viewer.unprotected_rows().is_empty());
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    std::fs::remove_dir_all(dir).unwrap();
}

/// "Do not ask again" with a copy, from the button or from Save As, is no permission to write over a
/// protected original: not in this document, not in another one, and not after a restart.
#[cfg(test)]
#[gpui::test]
fn do_not_ask_again_for_a_copy_still_asks_for_the_original(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::PreferenceEdit;

    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("protected-copy-tick", cx);
    let profile = dir.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    // As after a start of the app with this document open: only the settings remember an answer.
    let restart = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        view.update_in(cx, |viewer, _, cx| {
            cx.set_global(Settings::load(Some(&profile)));
            viewer.shared().unwrap().update(cx, |shared, _| {
                shared.protected = true;
                shared.forget_unprotected_answers();
            });
        });
    };
    let asks = |saving: Saving, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |viewer, window, cx| {
            viewer.save_guarded(saving, window, cx);
            let asks = !viewer.unprotected_rows().is_empty();
            if asks {
                viewer.dismiss(window, cx);
            }
            asks
        })
    };
    // Ticks the box and presses `answer`.
    let tick = |saving: Saving, answer: &str, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |viewer, window, cx| {
            viewer.save_guarded(saving, window, cx);
            viewer.activate_row(0, 1, window, cx);
            let rows = viewer.unprotected_rows();
            assert_eq!(rows[0], "dont-show:true");
            let row = rows.iter().position(|row| row == answer).unwrap();
            viewer.activate_row(row, 1, window, cx);
        });
    };
    let cancel_picker = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
    };

    for (saving, answer) in [(Saving::Repair, "save-copy"), (Saving::SaveAs, "continue")] {
        restart(cx);
        tick(saving, answer, cx);
        cancel_picker(cx);
        assert!(asks(Saving::Repair, cx), "the original, in this document");
        restart(cx);
        assert!(asks(Saving::Repair, cx), "the original, after a restart");
        assert!(!asks(Saving::SaveAs, cx), "a copy is not asked about again");
        cancel_picker(cx);
        // The switch in the settings, off and on again, takes the answer back.
        cx.update(|_, cx| {
            for suppress in [true, false] {
                let edit = PreferenceEdit::SuppressUnencryptedSaveNotice(suppress);
                Settings::set_preference(edit, cx);
            }
        });
        restart(cx);
        assert!(
            asks(Saving::SaveAs, cx),
            "the switch asks about copies again"
        );
    }

    // Ticked while writing over the original, it holds for both.
    tick(Saving::Repair, "continue", cx);
    restart(cx);
    cx.update(|_, cx| {
        let settings = cx.global::<Settings>();
        assert!(settings.suppresses_unencrypted_notice(false));
        assert!(settings.suppresses_unencrypted_notice(true));
    });
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[gpui::test]
fn unencrypted_save_dialog_uses_checkbox_and_suppresses_notice_on_continue(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("unencrypted-checkbox", cx);

    view.update_in(cx, |viewer, window, cx| {
        viewer.show_panel(
            Panel::Unprotected(UnprotectedDialog {
                pending: PendingWrite::Save(Saving::Save, None),
                copy: false,
                dont_show: false,
            }),
            window,
            cx,
        );
        if let Some(dialog) = &mut viewer.controls.dialog {
            dialog.selected = 4;
        }
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // Real Checkbox is rendered with debug bounds and starts unchecked.
    let checkbox = cx
        .debug_bounds("unencrypted-save-dont-show-again")
        .expect("unencrypted save dialog must render ui::Checkbox");
    assert_eq!(
        cx.update(|_, cx| view.read(cx).unprotected_rows()),
        vec![
            "dont-show:false",
            "cancel",
            "save-copy",
            "continue",
            "close"
        ]
    );

    // Clicking the checkbox toggles dont_show without closing the dialog.
    cx.simulate_click(checkbox.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).controls.dialog.is_some()));
    assert_eq!(
        cx.update(|_, cx| view.read(cx).unprotected_rows()),
        vec!["dont-show:true", "cancel", "save-copy", "continue", "close"]
    );

    // Dismissing on Cancel leaves the setting unsuppressed.
    view.update_in(cx, |viewer, window, cx| {
        viewer.unprotected_row(CANCEL, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).controls.dialog.is_none()));
    assert!(
        cx.update(|_, cx| !cx.global::<Settings>().suppresses_unencrypted_notice(true)),
        "Cancel must not suppress future unencrypted-save notices"
    );

    view.update_in(cx, |viewer, window, cx| {
        viewer.show_panel(
            Panel::Unprotected(UnprotectedDialog {
                pending: PendingWrite::Save(Saving::Save, None),
                copy: false,
                dont_show: false,
            }),
            window,
            cx,
        );
        viewer.controls.dialog.as_mut().unwrap().selected = 4;
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).controls.dialog.is_none()));

    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[gpui::test]
fn password_dialog_clicking_field_selects_without_submitting(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("password-field-click", cx);
    let path = dir.join("locked.pdf");

    view.update_in(cx, |viewer, window, cx| {
        viewer.close(cx);
        let id = viewer.next_document;
        viewer.unlocked(
            id,
            path.clone(),
            (Ok(Unlock::NeedsPassword), None),
            window,
            cx,
        );
    });
    cx.run_until_parked();

    cx.simulate_input("abc");
    cx.run_until_parked();

    // Move selection away to OPEN, then activate FIELD: must focus FIELD without submitting.
    view.update_in(cx, |viewer, window, cx| {
        if let Some(dialog) = &mut viewer.controls.dialog {
            dialog.selected = OPEN;
        }
        viewer.activate_row(FIELD, 1, window, cx);
        assert_eq!(
            viewer.controls.dialog.as_ref().map(|d| d.selected),
            Some(FIELD)
        );
        assert_eq!(
            viewer.password_rows(cx),
            vec![
                "field:3",
                "cancel",
                "open",
                "incorrect:false",
                "checking:false"
            ]
        );
    });

    // Activating OPEN submits the password.
    view.update_in(cx, |viewer, window, cx| {
        viewer.activate_row(OPEN, 1, window, cx);
        assert_eq!(
            viewer.password_rows(cx),
            vec![
                "field:0",
                "cancel",
                "open",
                "incorrect:false",
                "checking:true"
            ]
        );
    });

    // 3. Pasting up to 4,095 bytes succeeds; exceeding 4,095 bytes gives visible feedback.
    view.update_in(cx, |viewer, window, cx| {
        viewer.dismiss(window, cx);
        viewer.clear_error(cx);
        let id = viewer.next_document;
        viewer.unlocked(
            id,
            path.clone(),
            (Ok(Unlock::NeedsPassword), None),
            window,
            cx,
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("p".repeat(2_000)));
        assert!(viewer.password_paste(window, cx));
        assert_eq!(
            viewer.password_rows(cx),
            vec![
                "field:2000",
                "cancel",
                "open",
                "incorrect:false",
                "checking:false"
            ]
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("q".repeat(2_096)));
        assert!(viewer.password_paste(window, cx));
        assert_eq!(
            viewer.password_rows(cx),
            vec![
                "field:2000",
                "cancel",
                "open",
                "incorrect:false",
                "checking:false",
                "too-long:true"
            ]
        );
    });

    std::fs::remove_dir_all(dir).unwrap();
}
