//! A change of the pages or of the file on disk makes the result of a running OCR unusable, so the
//! reader decides first: wait, or stop OCR and go on.
use super::{Dialog, Panel, protected::Saving, text};
use crate::{
    ocr::session::Status,
    pilot_edit::PageOp,
    viewport::{TabEvent, Viewer, editor::SaveAsReceipt},
};
use gpui::{Context, Window};

/// What waits for the answer.
pub(in crate::viewport) enum AfterOcr {
    /// A page operation and the generation its pages were chosen on.
    Pages(PageOp, u64),
    WhiteboardPage,
    /// Undo or Redo of a change of the bytes.
    Step {
        redo: bool,
    },
    Equalize,
    Optimize,
    Save(Saving, Option<SaveAsReceipt>),
}

pub(in crate::viewport) struct StopOcrDialog {
    after: AfterOcr,
    /// The dialog that asked, shown again after the answer.
    under: Option<Box<Dialog>>,
}

impl StopOcrDialog {
    /// The catalog key of what the waiting action does to the result.
    pub(super) fn reason(&self) -> &'static str {
        match self.after {
            AfterOcr::Save(..) | AfterOcr::Optimize => "ocr.stillRunning.save",
            AfterOcr::Pages(..)
            | AfterOcr::WhiteboardPage
            | AfterOcr::Step { .. }
            | AfterOcr::Equalize => "ocr.stillRunning.pages",
        }
    }

    pub(super) fn into_under(self) -> Option<Dialog> {
        self.under.map(|dialog| *dialog)
    }
}

impl Viewer {
    /// OCR reads the bytes of this document now, and its result fits only them.
    pub(crate) fn ocr_reading(&self, cx: &gpui::App) -> bool {
        self.shared().is_some_and(|shared| {
            let ocr = &shared.read(cx).ocr;
            matches!(ocr.status, Status::Running(_)) && !ocr.stopping
        })
    }

    /// Asks through the window, which an action started without one cannot reach.
    pub(in crate::viewport) fn ask_after_ocr(&mut self, after: AfterOcr, cx: &mut Context<Self>) {
        self.controls.after_ocr = Some(after);
        cx.emit(TabEvent::StopOcr);
    }

    pub(crate) fn show_stop_ocr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(after) = self.controls.after_ocr.take() else {
            return;
        };
        let under = self
            .controls
            .dialog
            .take_if(|dialog| matches!(dialog.panel, Panel::Equalize(_) | Panel::Optimize(_)))
            .map(Box::new);
        self.show_panel(Panel::StopOcr(StopOcrDialog { after, under }), window, cx);
    }

    /// Stop OCR and continue.
    pub(super) fn stop_ocr_and_go_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.controls.dialog.take() else {
            return;
        };
        window.focus(&dialog.previous, cx);
        let Panel::StopOcr(StopOcrDialog { after, under }) = dialog.panel else {
            return;
        };
        self.controls.dialog = under.map(|dialog| *dialog);
        if let Some(shared) = self.shared().cloned() {
            shared.update(cx, |shared, cx| shared.cancel_ocr(cx));
        }
        match after {
            AfterOcr::Pages(op, generation) => self.run_page_op(op, generation, cx),
            AfterOcr::WhiteboardPage => self.add_whiteboard_page(cx),
            AfterOcr::Step { redo } => self.history(redo, cx),
            AfterOcr::Equalize => self.equalize_apply(window, cx),
            AfterOcr::Optimize => self.optimize_start(cx),
            AfterOcr::Save(saving, receipt) => {
                self.save_guarded_with_receipt(saving, receipt, window, cx)
            }
        }
        cx.notify();
    }

    /// The question's title and text.
    pub(super) fn stop_ocr_copy(&self, dialog: &StopOcrDialog, cx: &gpui::App) -> (String, String) {
        let reason = text(cx, dialog.reason());
        let body = match self.job_pages_done(cx) {
            Some(done) => format!("{reason} {done}"),
            None => reason,
        };
        (text(cx, "ocr.stillRunning.title"), body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ocr::run::Phase,
        viewport::tab::tests::editable_tab,
        workspace::close::{Confirmations, Decision, Scope},
    };
    use gpui::{Entity, Modifiers, MouseButton, VisualTestContext};
    use std::{cell::Cell, rc::Rc};

    fn read_text(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().unwrap().clone();
            shared.update(cx, |shared, cx| {
                shared.ocr.status = Status::Running(Phase::Processing {
                    done: 120,
                    total: 500,
                });
                shared.ocr.stopping = false;
                cx.notify();
            });
        });
        cx.run_until_parked();
    }

    fn highlight(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
        view.update_in(cx, |viewer, _, cx| {
            let (document, mut edits) = viewer.edit_snapshot().unwrap();
            let page = document.pages[0];
            edits
                .highlight(0, page, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                .unwrap();
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
    }

    fn asking(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> bool {
        cx.read(|cx| view.read(cx).controls.dialog_kind() == Some("stop-ocr"))
    }

    /// The run was not told to stop, and no page operation holds the document.
    fn untouched(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> bool {
        cx.read(|cx| {
            let viewer = view.read(cx);
            viewer.ocr_reading(cx) && !viewer.shared().unwrap().read(cx).paging
        })
    }

    fn click(button: &'static str, cx: &mut VisualTestContext) {
        cx.refresh().unwrap();
        cx.run_until_parked();
        let at = cx.debug_bounds(button).unwrap().center();
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    }

    fn delete_first_page(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
        view.update_in(cx, |viewer, _, cx| {
            let generation = viewer.shown_generation();
            viewer.run_page_op(PageOp::Delete { pages: vec![0] }, generation, cx);
        });
        // The workspace answers `TabEvent::StopOcr` with this.
        view.update_in(cx, |viewer, window, cx| viewer.show_stop_ocr(window, cx));
    }

    #[gpui::test]
    fn a_page_change_during_ocr_asks_and_waiting_keeps_the_run(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-page-change", cx);
        read_text(&view, cx);
        delete_first_page(&view, cx);
        assert!(asking(&view, cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let Panel::StopOcr(question) = &viewer.controls.dialog.as_ref().unwrap().panel else {
                panic!("the question is open");
            };
            let (title, body) = viewer.stop_ocr_copy(question, cx);
            assert_eq!(title, "OCR is still running");
            assert_eq!(
                body,
                "This change makes the OCR result unusable. 120 of 500 pages are done."
            );
        });

        // Enter takes the safe answer.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!asking(&view, cx));
        assert!(untouched(&view, cx));

        delete_first_page(&view, cx);
        click("dialog-button-1", cx);
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.ocr_reading(cx), "OCR was told to stop");
            assert!(
                viewer.shared().unwrap().read(cx).ocr.stopping,
                "the run ends as a cancelled one"
            );
        });
        assert!(!asking(&view, cx), "one answer is enough");
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The document holds a change of its bytes with a highlight on top of it.
    fn change_bytes(dir: &std::path::Path, view: &Entity<Viewer>, cx: &mut VisualTestContext) {
        use crate::{pilot_edit::NoteDrafts, store::Store, viewport::PilotEdit};
        let source = dir.join("sample.pdf");
        let revision = crate::engine::file_revision(&source).unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let mut edits = PilotEdit::new(source, Some(store));
        edits.import(Vec::new(), &revision).unwrap();
        let basis = edits.ocr_basis().unwrap();
        let candidate = dir.join("candidate.pdf");
        std::fs::write(&candidate, b"%PDF-1.4\n% changed\n").unwrap();
        let adopted = edits
            .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
            .unwrap();
        edits.ocr_adopted(adopted);
        view.update_in(cx, |viewer, _, cx| viewer.commit_edits(edits, cx));
        cx.run_until_parked();
        highlight(view, cx);
    }

    #[gpui::test]
    fn undo_and_redo_of_a_byte_change_ask_during_ocr(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-undo", cx);
        change_bytes(&dir, &view, cx);
        let step = |redo, cx: &mut VisualTestContext| {
            view.update_in(cx, |viewer, _, cx| viewer.history(redo, cx));
            // The workspace answers `TabEvent::StopOcr` with this.
            view.update_in(cx, |viewer, window, cx| viewer.show_stop_ocr(window, cx));
            cx.run_until_parked();
        };
        let steps = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let shared = view.read(cx).shared().unwrap().read(cx);
                let edits = shared.edits.as_ref().unwrap();
                (edits.can_undo(), edits.can_redo())
            })
        };
        read_text(&view, cx);
        step(false, cx);
        assert!(!asking(&view, cx), "OCR does not depend on a highlight");
        assert!(untouched(&view, cx));
        assert_eq!(steps(cx), (true, true));

        step(false, cx);
        assert!(asking(&view, cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(untouched(&view, cx));
        assert_eq!(steps(cx), (true, true), "nothing was undone");

        step(false, cx);
        click("dialog-button-1", cx);
        cx.run_until_parked();
        assert!(!asking(&view, cx), "one answer is enough");
        assert!(!cx.read(|cx| view.read(cx).ocr_reading(cx)));
        assert_eq!(steps(cx), (false, true), "the change was undone");

        read_text(&view, cx);
        step(true, cx);
        assert!(asking(&view, cx));
        click("dialog-button-1", cx);
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).ocr_reading(cx)));
        assert_eq!(steps(cx), (true, true), "the change is back");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn only_a_save_that_writes_asks_during_ocr(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-save", cx);
        read_text(&view, cx);
        let save = |cx: &mut VisualTestContext| {
            view.update_in(cx, |viewer, window, cx| {
                viewer.save_guarded(Saving::Save, window, cx)
            });
            cx.run_until_parked();
        };
        save(cx);
        assert!(!asking(&view, cx), "a clean Save writes nothing");

        highlight(&view, cx);
        save(cx);
        assert!(asking(&view, cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(untouched(&view, cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.editor.last_publish_target, None);
            assert!(viewer.shared().unwrap().read(cx).dirty());
        });

        save(cx);
        click("dialog-button-1", cx);
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.editor.last_publish_target.is_some(), "it saves");
            assert!(!viewer.ocr_reading(cx));
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn closing_during_ocr_asks_before_the_run_is_thrown_away(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-close", cx);
        let answer = Rc::new(Cell::new(None));
        let _events = cx.update(|_, cx| {
            let answer = answer.clone();
            cx.subscribe(&view, move |_, event: &TabEvent, _| match event {
                TabEvent::Cancelled(_) => answer.set(Some(false)),
                TabEvent::Discarded { .. } => answer.set(Some(true)),
                _ => {}
            })
        });
        let close = |survives, cx: &mut VisualTestContext| {
            let decision = view.update_in(cx, |viewer, window, cx| {
                viewer.may_close(Scope::Tab, survives, &Confirmations::default(), window, cx)
            });
            cx.refresh().unwrap();
            cx.run_until_parked();
            decision
        };
        assert!(matches!(close(false, cx), Decision::Ready));

        read_text(&view, cx);
        assert!(
            matches!(close(true, cx), Decision::Ready),
            "another tab keeps the document and its OCR"
        );
        assert!(matches!(close(false, cx), Decision::Prompted));
        assert!(
            cx.debug_bounds("dialog-button-2").is_none(),
            "nothing to save, so two answers"
        );
        cx.read(|cx| {
            let viewer = view.read(cx);
            let Panel::ConfirmClose { changes, .. } =
                &viewer.controls.dialog.as_ref().unwrap().panel
            else {
                panic!("the question is open");
            };
            let (title, body) = viewer.confirm_stop_copy(changes, cx);
            assert!(title.starts_with("Stop reading text in "));
            assert_eq!(body, "120 of 500 pages are done. Closing stops OCR.");
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(answer.take(), Some(false), "Enter keeps OCR running");
        assert!(untouched(&view, cx));

        assert!(matches!(close(false, cx), Decision::Prompted));
        click("dialog-button-1", cx);
        cx.run_until_parked();
        assert_eq!(answer.take(), Some(true));

        // With unsaved edits the question about them stays, with its three answers.
        highlight(&view, cx);
        assert!(matches!(close(false, cx), Decision::Prompted));
        assert!(cx.debug_bounds("dialog-button-2").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
