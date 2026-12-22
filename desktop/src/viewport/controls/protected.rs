//! Signed, protected and damaged inputs in a view (M18), after `DocumentPasswordDialog.vue`,
//! `UnencryptedSaveDialog.vue` and `preparePdf`. A PDF whose open fails as `encrypted` asks for its
//! password and opens as its decrypted copy; one that fails as `corrupt-xref` opens as its repaired
//! copy. Cancelling the password question is not a failure of the file: it says nothing and leaves the
//! view empty. The typed password lives in a `Secret`: the field shows a dot per character, and
//! neither the log nor the agent snapshot ever sees it.
use super::{Dialog, Panel, Status, Viewer};
use crate::{
    pilot_edit::{MAX_PASSWORD_BYTES, PilotEdit, Secret, Unlock, opens_prepared},
    shell::{settings::Settings, theme::Theme},
    viewport::{Error, TabEvent},
    workspace::{
        document::{self, SharedDocument},
        session::Session,
    },
};
use gpui::{
    AnyElement, App, ClickEvent, Context, KeyDownEvent, MouseButton, MouseDownEvent, Role,
    SharedString, Window, div, prelude::*,
};
use serde_json::json;
use std::path::PathBuf;

const FIELD: usize = 0;
const CANCEL: usize = 1;
const OPEN: usize = 2;
const DONT_SHOW: usize = 0;
const CONTINUE: usize = 2;

pub(in crate::viewport) struct PasswordDialog {
    path: PathBuf,
    secret: Secret,
    /// The last password was not accepted.
    incorrect: bool,
    /// The last typed or pasted input exceeded `MAX_PASSWORD_BYTES`.
    too_long: bool,
    /// The engine is trying the password: the dialog takes no input meanwhile.
    checking: bool,
}

/// The Save that waits for the answer to the unprotected-save notice.
#[derive(Clone, Copy, Debug)]
pub(in crate::viewport) enum Saving {
    Save,
    SaveAs,
    Repair,
}

pub(in crate::viewport) struct UnprotectedDialog {
    saving: Saving,
    dont_show: bool,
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
        if let Some(shared) = document::find_prepared(&path, cx) {
            self.join_prepared(shared, cx);
            return;
        }
        self.status = Status::Opening;
        self.attempt(path, None, window, cx);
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
            self.open_error("errors.file.open", Some(path.to_owned()), cx);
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
        let task = cx.background_executor().spawn(async move {
            // The secret is wiped when this ends, whatever the engine said.
            PilotEdit::unlock(&source, &store, secret.as_ref())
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
        result: Result<Unlock, Error>,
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
                let shared = document::prepared(path, *edits, cx);
                self.join_prepared(shared, cx);
            }
            Ok(Unlock::NeedsPassword) => {
                self.status = Status::Empty;
                let retry = match self.password_dialog() {
                    Some(dialog) => {
                        dialog.incorrect = true;
                        dialog.checking = false;
                        dialog.secret.clear();
                        true
                    }
                    None => false,
                };
                self.record(json!({"event": "password-needed", "incorrect": retry}));
                if !retry {
                    let dialog = PasswordDialog {
                        path,
                        secret: Secret::default(),
                        incorrect: false,
                        too_long: false,
                        checking: false,
                    };
                    self.show_panel(Panel::Password(dialog), window, cx);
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
        let task = cx
            .background_executor()
            .spawn(async move { PilotEdit::repair_open(&source, &store) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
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
                        let shared = document::prepared(path, edits, cx);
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
        self.open_error(key, Some(path), cx);
        self.open_failed(cx);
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
    pub(super) fn password_rows(&self) -> Vec<String> {
        let Some(Dialog {
            panel: Panel::Password(dialog),
            ..
        }) = &self.controls.dialog
        else {
            return Vec::new();
        };
        let mut rows = vec![
            format!("field:{}", dialog.secret.chars()),
            "cancel".into(),
            "open".into(),
            format!("incorrect:{}", dialog.incorrect),
            format!("checking:{}", dialog.checking),
        ];
        if dialog.too_long {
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
            selected,
            focus,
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
                let focus = focus.clone();
                window.focus(&focus, cx);
            }
            OPEN if !dialog.secret.is_empty() => {
                dialog.checking = true;
                dialog.incorrect = false;
                dialog.too_long = false;
                let secret = dialog.secret.take();
                let path = dialog.path.clone();
                self.status = Status::Opening;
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

    pub(super) fn password_paste(&mut self, cx: &mut Context<Self>) -> bool {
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
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            dialog.too_long = !dialog.secret.push(text.trim_end_matches(['\r', '\n']));
            dialog.incorrect = false;
            cx.notify();
        }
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
            selected,
            ..
        }) = &mut self.controls.dialog
        else {
            return false;
        };
        if dialog.checking {
            if key == "escape" {
                self.dismiss(window, cx);
                cx.notify();
            }
            return true;
        }
        let row = *selected;
        match key {
            "escape" => self.dismiss(window, cx),
            "tab" | "down" | "up" => {
                let back = key == "up" || (key == "tab" && m.shift);
                *selected = if back { (row + 2) % 3 } else { (row + 1) % 3 };
            }
            "enter" if !event.is_held => {
                let row = if row == FIELD { OPEN } else { row };
                self.password_row(row, window, cx)
            }
            "space" if row != FIELD && !event.is_held => self.password_row(row, window, cx),
            "backspace" if row == FIELD => {
                dialog.secret.pop();
                dialog.incorrect = false;
                dialog.too_long = false;
            }
            "v" if row == FIELD && (m.platform || m.control) && !m.alt => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    dialog.too_long = !dialog.secret.push(text.trim_end_matches(['\r', '\n']));
                    dialog.incorrect = false;
                }
            }
            _ if row == FIELD && !m.platform && !m.control => {
                if let Some(typed) = event.keystroke.key_char.as_deref()
                    && !typed.is_empty()
                    && !typed.chars().any(char::is_control)
                {
                    dialog.too_long = !dialog.secret.push(typed);
                    dialog.incorrect = false;
                }
            }
            _ => {}
        }
        cx.notify();
        true
    }

    /// Save, Save As or Repair PDF and Save, after the unprotected-save notice when the document asks
    /// for it (`unencryptedSaveNoticeGate`).
    pub(super) fn save_guarded(
        &mut self,
        saving: Saving,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A clean Save writes nothing, so it has nothing to warn about.
        let asks = self.shared().is_some_and(|shared| {
            let shared = shared.read(cx);
            shared.asks_before_save(cx)
                && (matches!(saving, Saving::Repair) || shared.dirty() || shared.save_failed())
        });
        if !asks {
            return self.run_save(saving, cx);
        }
        self.record(json!({"event": "unprotected-notice"}));
        let dialog = UnprotectedDialog {
            saving,
            dont_show: false,
        };
        self.show_panel(Panel::Unprotected(dialog), window, cx);
        if let Some(dialog) = &mut self.controls.dialog {
            dialog.selected = CONTINUE;
        }
    }

    fn run_save(&mut self, saving: Saving, cx: &mut Context<Self>) {
        match saving {
            Saving::Save => self.save(cx),
            Saving::SaveAs => self.save_as(cx),
            Saving::Repair => self.repair_and_save(cx),
        }
    }

    pub(super) fn unprotected_rows(&self) -> Vec<String> {
        let Some(Dialog {
            panel: Panel::Unprotected(dialog),
            ..
        }) = &self.controls.dialog
        else {
            return Vec::new();
        };
        vec![
            format!("dont-show:{}", dialog.dont_show),
            "cancel".into(),
            "continue".into(),
        ]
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
        match index {
            DONT_SHOW => dialog.dont_show = !dialog.dont_show,
            CONTINUE => {
                let (saving, dont_show) = (dialog.saving, dialog.dont_show);
                if let Some(dialog) = self.controls.dialog.take() {
                    window.focus(&dialog.previous, cx);
                }
                // The acknowledgement belongs to this open of the document, not to its path.
                if let Some(shared) = self.shared().cloned() {
                    shared.update(cx, |shared, _| shared.allow_unprotected_save());
                }
                if dont_show {
                    Settings::suppress_unencrypted_notice(cx);
                }
                self.record(json!({"event": "unprotected-accepted", "dontShow": dont_show}));
                self.run_save(saving, cx);
            }
            _ => self.dismiss(window, cx),
        }
        cx.notify();
    }

    pub(super) fn unprotected_cancelled(&mut self, cx: &mut Context<Self>) {
        self.record(json!({"event": "save-cancelled"}));
        self.settle_close(false, cx);
    }

    pub(super) fn protected_overlay(
        &self,
        dialog: &Dialog,
        _: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let (title, description, rows, note): (
            String,
            String,
            Vec<(String, String)>,
            Option<String>,
        ) = match &dialog.panel {
            Panel::Password(password) => {
                let name = password
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let dots = "•".repeat(password.secret.chars());
                (
                    text(cx, "errors.file.passwordPromptTitle"),
                    text(cx, "errors.file.passwordPromptDescription").replace("{name}", &name),
                    vec![
                        (text(cx, "errors.file.passwordPromptLabel"), dots),
                        (text(cx, "common.cancel"), "Esc".into()),
                        (text(cx, "errors.file.passwordPromptOpen"), String::new()),
                    ],
                    if password.too_long {
                        Some(
                            text(cx, "errors.file.passwordPromptTooLong")
                                .replace("{limit}", &MAX_PASSWORD_BYTES.to_string()),
                        )
                    } else {
                        password
                            .incorrect
                            .then(|| text(cx, "errors.file.passwordPromptIncorrect"))
                    },
                )
            }
            Panel::Unprotected(notice) => (
                text(cx, "errors.save.unencryptedTitle"),
                text(cx, "errors.save.unencryptedDescription"),
                vec![
                    (
                        text(cx, "errors.save.unencryptedDontShowAgain"),
                        if notice.dont_show { "✓" } else { "—" }.into(),
                    ),
                    (text(cx, "common.cancel"), "Esc".into()),
                    (text(cx, "errors.save.unencryptedContinue"), String::new()),
                ],
                None,
            ),
            _ => return div().into_any_element(),
        };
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
        let mut rows = rows.into_iter();
        let (field_label, value) = rows.next().unwrap_or_default();
        // The field (or the option) stays a row the keys reach; Cancel and the action are buttons.
        let selected = dialog.selected == FIELD;
        let announced = if matches!(dialog.panel, Panel::Password(_)) {
            // A password is announced by its length alone.
            field_label.clone()
        } else {
            format!("{field_label} {value}")
        };
        let is_password = matches!(dialog.panel, Panel::Password(_));
        let field = div()
            .id(("protected-row", FIELD))
            .role(Role::Button)
            .aria_label(SharedString::from(announced))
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
            .child(div().min_w_0().whitespace_normal().child(field_label))
            .child(div().text_color(theme.primary).child(value))
            .on_click({
                let press = row(FIELD);
                move |_: &ClickEvent, window, cx| press(window, cx)
            });
        #[cfg(target_os = "linux")]
        let field = field.when(is_password, |el| {
            let entity = entity.clone();
            el.on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                entity.update(cx, |viewer, cx| {
                    if let Some(Dialog {
                        panel: Panel::Password(dialog),
                        selected,
                        ..
                    }) = &mut viewer.controls.dialog
                    {
                        if dialog.checking {
                            return;
                        }
                        *selected = FIELD;
                        if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
                            dialog.secret.push(text.trim_end_matches(['\r', '\n']));
                            dialog.incorrect = false;
                            cx.notify();
                        }
                    }
                });
            })
        });
        #[cfg(not(target_os = "linux"))]
        let _ = is_password;
        let (cancel, _) = rows.next().unwrap_or_default();
        let (action, _) = rows.next().unwrap_or_default();
        let dismiss = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            }
        };
        crate::ui::Dialog::new(&dialog.focus, title)
            .close_ring(!matches!(dialog.panel, Panel::Password(_)))
            .description(description)
            .keyboard(false)
            .selected(dialog.selected.checked_sub(1))
            .on_dismiss(text(cx, "common.close"), dismiss)
            .child(field)
            .children(note.map(|note| {
                div()
                    .id("password-error")
                    .role(Role::Alert)
                    .aria_label(SharedString::from(note.clone()))
                    .text_color(theme.warning)
                    .whitespace_normal()
                    .child(note)
            }))
            .button(crate::ui::DialogButton::secondary(cancel, row(1)))
            .button(crate::ui::DialogButton::primary(action, row(2)))
            .into_any_element()
    }
}

#[cfg(test)]
#[gpui::test]
fn open_refusals_keep_the_retry_path_and_select_the_localized_reason(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("open-refusals", cx);
    view.update(cx, |viewer, cx| {
        viewer.close(cx);
        for (name, code, expected) in [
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
        ] {
            let path = dir.join(name);
            viewer.options.file = Some(path.clone());
            viewer.opened(
                viewer.next_document,
                Err(Error::new(code, "raw engine detail")),
                cx,
            );
            assert_eq!(
                viewer.controls.error,
                Some((expected, Some(path))),
                "{code}"
            );
        }
    });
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
        viewer.show_panel(
            Panel::Password(PasswordDialog {
                path: path.clone(),
                secret: Secret::default(),
                incorrect: false,
                too_long: false,
                checking: true,
            }),
            window,
            cx,
        );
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
        viewer.show_panel(
            Panel::Password(PasswordDialog {
                path: path.clone(),
                secret: Secret::default(),
                incorrect: false,
                too_long: false,
                checking: true,
            }),
            window,
            cx,
        );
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
fn password_dialog_clicking_field_selects_without_submitting(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("password-field-click", cx);
    let path = dir.join("locked.pdf");

    let key = |ch: &str| KeyDownEvent {
        keystroke: gpui::Keystroke {
            key: ch.to_owned(),
            key_char: Some(ch.to_owned()),
            modifiers: gpui::Modifiers::default(),
        },
        is_held: false,
        prefer_character_input: false,
    };

    // 1. Typing a partial password and clicking/activating FIELD must keep the dialog open,
    //    select FIELD, keep checking false, and preserve the secret; Enter submits it.
    view.update_in(cx, |viewer, window, cx| {
        viewer.close(cx);
        viewer.clear_error(cx);
        viewer.show_panel(
            Panel::Password(PasswordDialog {
                path: path.clone(),
                secret: Secret::default(),
                incorrect: false,
                too_long: false,
                checking: false,
            }),
            window,
            cx,
        );
        for ch in ["a", "b", "c"] {
            assert!(viewer.password_key(&key(ch), window, cx));
        }
        assert_eq!(
            viewer.password_rows(),
            vec![
                "field:3",
                "cancel",
                "open",
                "incorrect:false",
                "checking:false"
            ]
        );

        // Move selection away, then click/activate the FIELD row.
        if let Some(dialog) = &mut viewer.controls.dialog {
            dialog.selected = OPEN;
        }
        viewer.activate_row(FIELD, 1, window, cx);

        let dialog = viewer
            .controls
            .dialog
            .as_ref()
            .expect("clicking FIELD must leave the password dialog open");
        assert_eq!(dialog.selected, FIELD);
        assert!(viewer.controls.error.is_none());
        assert_eq!(
            viewer.password_rows(),
            vec![
                "field:3",
                "cancel",
                "open",
                "incorrect:false",
                "checking:false"
            ]
        );

        // Pressing Enter while on FIELD submits the password.
        let enter = KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        assert!(viewer.password_key(&enter, window, cx));
        assert_eq!(
            viewer.password_rows(),
            vec![
                "field:0",
                "cancel",
                "open",
                "incorrect:false",
                "checking:true"
            ]
        );
    });

    // 2. Activating OPEN directly also submits after a FIELD click left the secret intact.
    view.update_in(cx, |viewer, window, cx| {
        viewer.dismiss(window, cx);
        viewer.clear_error(cx);
        viewer.show_panel(
            Panel::Password(PasswordDialog {
                path: path.clone(),
                secret: Secret::default(),
                incorrect: false,
                too_long: false,
                checking: false,
            }),
            window,
            cx,
        );
        for ch in ["x", "y", "z"] {
            assert!(viewer.password_key(&key(ch), window, cx));
        }
        viewer.activate_row(FIELD, 1, window, cx);
        assert_eq!(
            viewer.password_rows(),
            vec![
                "field:3",
                "cancel",
                "open",
                "incorrect:false",
                "checking:false"
            ]
        );

        viewer.activate_row(OPEN, 1, window, cx);
        assert_eq!(
            viewer.password_rows(),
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
        viewer.show_panel(
            Panel::Password(PasswordDialog {
                path: path.clone(),
                secret: Secret::default(),
                incorrect: false,
                too_long: false,
                checking: false,
            }),
            window,
            cx,
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("p".repeat(2_000)));
        assert!(viewer.password_paste(cx));
        assert_eq!(
            viewer.password_rows(),
            vec![
                "field:2000",
                "cancel",
                "open",
                "incorrect:false",
                "checking:false"
            ]
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("q".repeat(2_096)));
        assert!(viewer.password_paste(cx));
        assert_eq!(
            viewer.password_rows(),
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
