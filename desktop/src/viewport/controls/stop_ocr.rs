//! A change of the pages or of the file on disk makes the result of a running OCR unusable, so the
//! reader decides first: wait, or stop OCR and go on.
use super::{Dialog, Panel, protected::Saving, text};
use crate::{
    ocr::session::Status,
    pilot_edit::{PageOp, StepTicket},
    viewport::{TabEvent, Viewer, agent::PageReceipt, editor::SaveReceipt},
    workspace::{close::Job, document::SaveIntent},
};
use gpui::{Context, Window};

/// What waits for the answer.
pub(in crate::viewport) enum AfterOcr {
    /// A page operation, the generation its pages were chosen on, and the agent that asked for it.
    Pages(PageOp, u64, Option<PageReceipt>),
    /// Undo or Redo of one change of the bytes, and the history it was chosen on.
    Step {
        redo: bool,
        turn: Option<crate::assistant::scope::Turn>,
        ticket: Box<StepTicket>,
    },
    Equalize,
    Optimize,
    Save(Saving, Option<SaveReceipt>),
    /// A save whose destination is chosen already.
    Publish(SaveIntent, Option<SaveReceipt>),
}

pub(in crate::viewport) struct StopOcrDialog {
    after: AfterOcr,
    /// The run the question is about. The answer stops no other one.
    run: Option<Job>,
    /// The dialog that asked, shown again after the answer.
    under: Option<Box<Dialog>>,
}

impl StopOcrDialog {
    fn obsolete(&self, viewer: &Viewer, cx: &gpui::App) -> bool {
        match &self.after {
            AfterOcr::Pages(_, generation, Some(r)) => {
                r.stale(viewer, cx) || viewer.shown_generation() != *generation
            }
            AfterOcr::Save(_, Some(r)) | AfterOcr::Publish(_, Some(r)) => r.stale(viewer, cx),
            AfterOcr::Step {
                turn: Some(turn),
                ticket,
                ..
            } => {
                !viewer.agent_current(turn, cx)
                    || !viewer.shared().is_some_and(|shared| {
                        shared
                            .read(cx)
                            .edits
                            .as_ref()
                            .is_some_and(|edits| ticket.belongs_to(edits))
                    })
            }
            _ => false,
        }
    }

    /// The catalog key of what the waiting action does to the result.
    pub(super) fn reason(&self) -> &'static str {
        match self.after {
            AfterOcr::Save(..) | AfterOcr::Publish(..) | AfterOcr::Optimize => {
                "ocr.stillRunning.save"
            }
            AfterOcr::Pages(..) | AfterOcr::Step { .. } | AfterOcr::Equalize => {
                "ocr.stillRunning.pages"
            }
        }
    }
}

impl Viewer {
    pub(in crate::viewport) fn dismiss_obsolete_ocr(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(Panel::StopOcr(q)) = self.controls.dialog.as_ref().map(|d| &d.panel)
            && q.obsolete(self, cx)
        {
            self.dismiss(window, cx);
        }
    }

    /// OCR reads the bytes of this document now, and its result fits only them.
    pub(crate) fn ocr_reading(&self, cx: &gpui::App) -> bool {
        self.shared().is_some_and(|shared| {
            let ocr = &shared.read(cx).ocr;
            matches!(ocr.status, Status::Running(_)) && !ocr.stopping
        })
    }

    /// The OCR run of this document now.
    pub(in crate::viewport) fn ocr_now(&self, cx: &gpui::App) -> Option<Job> {
        self.shared()?.read(cx).ocr_job()
    }

    /// OCR reads this document, and the question of the close under way did not name that run: it
    /// began later, or the document stays open in another pane.
    pub(in crate::viewport) fn save_stops_unnamed_ocr(&self, cx: &gpui::App) -> bool {
        let closing = self.controls.closing.as_ref();
        let named = |run| closing.is_some_and(|(_, changes)| changes.jobs.contains(&run));
        self.ocr_reading(cx) && !self.ocr_now(cx).is_some_and(named)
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
        let run = self.ocr_now(cx);
        self.show_panel(
            Panel::StopOcr(StopOcrDialog { after, run, under }),
            window,
            cx,
        );
    }

    /// OCR goes on. A close that waited for the Save ends as a cancelled one.
    pub(super) fn stop_ocr_cancelled(&mut self, question: StopOcrDialog, cx: &mut Context<Self>) {
        self.controls.dialog = question.under.map(|dialog| *dialog);
        if matches!(question.after, AfterOcr::Save(..) | AfterOcr::Publish(..)) {
            self.settle_close(false, cx);
        }
    }

    /// Stop OCR and continue. The action checks for a running OCR again, so a run that began after
    /// the question asks anew.
    pub(super) fn stop_ocr_and_go_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.controls.dialog.take() else {
            return;
        };
        window.focus(&dialog.previous, cx);
        let Panel::StopOcr(question) = dialog.panel else {
            return;
        };
        if question.obsolete(self, cx) {
            return self.stop_ocr_cancelled(question, cx);
        }
        let document = self.shared().map(|shared| shared.read(cx).key);
        if question
            .run
            .is_some_and(|run| Some(run.document) != document)
        {
            return self.stop_ocr_cancelled(question, cx);
        }
        if let AfterOcr::Save(saving, _) = &question.after
            && !saving.current(self, cx)
        {
            return self.stop_ocr_cancelled(question, cx);
        }
        // OCR added its result, or an edit in another view came first: the next step is another one.
        if let AfterOcr::Step { ticket, .. } = &question.after
            && !self.shared().is_some_and(|shared| {
                let edits = &shared.read(cx).edits;
                edits.as_ref().is_some_and(|edits| ticket.belongs_to(edits))
            })
        {
            return self.stop_ocr_cancelled(question, cx);
        }
        self.controls.dialog = question.under.map(|dialog| *dialog);
        // A step stops OCR itself, once it has started.
        if !matches!(question.after, AfterOcr::Step { .. })
            && question.run.is_some()
            && question.run == self.ocr_now(cx)
            && let Some(shared) = self.shared().cloned()
        {
            shared.update(cx, |shared, cx| shared.cancel_ocr(cx));
        }
        match question.after {
            AfterOcr::Pages(op, generation, agent) => {
                self.run_page_op_for(op, generation, agent, cx)
            }
            AfterOcr::Step { redo, turn, .. } => self.step_history(redo, turn, question.run, cx),
            AfterOcr::Equalize => self.equalize_apply(window, cx),
            AfterOcr::Optimize => self.optimize_start(cx),
            AfterOcr::Save(saving, receipt) => {
                self.save_guarded_with_receipt(saving, receipt, window, cx)
            }
            AfterOcr::Publish(intent, receipt) => self.publish_with_receipt(intent, receipt, cx),
        }
        cx.notify();
    }

    /// The question's title and text.
    pub(super) fn stop_ocr_copy(&self, dialog: &StopOcrDialog, cx: &gpui::App) -> (String, String) {
        let reason = text(cx, dialog.reason());
        let body = match self.ocr_pages_done(cx) {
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
        pilot_edit::NoteDrafts,
        store::Store,
        viewport::PilotEdit,
        viewport::tab::tests::editable_tab,
        workspace::close::{Changes, Confirmations, Decision, Scope},
    };
    use gpui::{Entity, Modifiers, MouseButton, VisualTestContext};
    use std::{cell::Cell, rc::Rc};

    fn admitted(
        view: &Entity<Viewer>,
        cx: &mut VisualTestContext,
    ) -> (
        crate::assistant::scope::Scopes,
        crate::assistant::scope::Turn,
    ) {
        use crate::assistant::{
            scope::{Binding, Scopes, Turn},
            workspace::Guard,
        };
        let scopes = Scopes::default();
        let guard = cx.read(|cx| {
            let viewer = view.read(cx);
            let tab = viewer.agent_tab(cx);
            Guard {
                tab_id: viewer.tab.id.clone(),
                instance: tab.instance,
                content: tab.content,
            }
        });
        let binding = Binding {
            session: "reader".into(),
            turn: scopes.next_turn(),
            window: 1,
            guard,
            leave_unsaved: false,
        };
        scopes.bind(binding.clone());
        let turn = Turn::of(&scopes, &binding);
        (scopes, turn)
    }

    #[gpui::test]
    fn receipt_stopped_save_as_does_not_take_the_readers_next_choice(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };
        let (dir, view, cx) = editable_tab("stopped-save-as", cx);
        let (scopes, turn) = admitted(&view, cx);
        scopes.revoke_session("reader");
        view.update_in(cx, |viewer, window, cx| {
            let _ = viewer.agent_action_for_turn(
                "file.save_as",
                &Default::default(),
                false,
                &turn,
                window,
                cx,
            );
        });
        assert!(
            !cx.did_prompt_for_new_path(),
            "stopped Save As reached the picker"
        );
        view.update_in(cx, |viewer, window, cx| {
            viewer.run_action(Action::Reader(Command::SaveAs), Origin::Menu, window, cx);
        });
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn receipt_changed_before_page_approval_keeps_ocr_running(cx: &mut gpui::TestAppContext) {
        obsolete_approval(false, cx);
    }

    #[gpui::test]
    fn receipt_stopped_before_page_approval_keeps_ocr_running(cx: &mut gpui::TestAppContext) {
        obsolete_approval(true, cx);
    }

    fn obsolete_approval(stop: bool, cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab(
            if stop {
                "stopped-approval"
            } else {
                "changed-approval"
            },
            cx,
        );
        read_text(&view, cx);
        let (scopes, turn) = admitted(&view, cx);
        let (mut receipt, mut wait, commit) =
            PageReceipt::new(serde_json::json!({}), std::time::Duration::from_secs(1));
        receipt.turn = turn;
        view.update_in(cx, |viewer, window, cx| {
            viewer.rail.selection.toggle(1);
            viewer.delete_pages(viewer.selected_page_targets(), Some(receipt), cx);
            viewer.show_stop_ocr(window, cx);
        });
        assert!(asking(&view, cx));
        if stop {
            scopes.revoke_session("reader");
            view.update_in(cx, |viewer, window, cx| {
                viewer.stop_ocr_and_go_on(window, cx)
            });
        } else {
            highlight(&view, cx);
            cx.refresh().unwrap();
            cx.run_until_parked();
        }
        assert!(!asking(&view, cx));
        assert!(untouched(&view, cx));
        assert!(commit.get().is_none());
        assert!(cx.update(|_, cx| (wait.poll)(cx)).unwrap().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn read_text(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().unwrap().clone();
            shared.update(cx, |shared, cx| {
                shared.ocr.begin(crate::ocr::session::Run::new(
                    Default::default(),
                    crate::ocr::chooser::Pages::All { count: 500 },
                    Default::default(),
                ));
                shared.ocr.status = Status::Running(Phase::Processing {
                    done: 120,
                    total: 500,
                });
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
            viewer.ocr_reading(cx) && !viewer.shared().unwrap().read(cx).paging()
        })
    }

    fn click(button: &'static str, cx: &mut VisualTestContext) {
        cx.refresh().unwrap();
        cx.run_until_parked();
        let at = cx.debug_bounds(button).unwrap().center();
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    }

    /// The run ended and another pane started the next one.
    fn next_run(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().unwrap().clone();
            shared.update(cx, |shared, cx| {
                shared.ocr.generation += 1;
                cx.notify();
            });
        });
        cx.run_until_parked();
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

    /// The Assistant's operation stays the Assistant's while the reader decides.
    #[gpui::test]
    fn an_agents_page_change_waits_for_the_answer_as_its_own(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-agent-page-change", cx);
        read_text(&view, cx);
        let (receipt, mut wait, commit) =
            PageReceipt::new(serde_json::json!({}), std::time::Duration::from_secs(1));
        view.update_in(cx, |viewer, _, cx| {
            let op = PageOp::Delete { pages: vec![0] };
            viewer.run_page_op_for(op, viewer.shown_generation(), Some(receipt), cx);
        });
        view.update_in(cx, |viewer, window, cx| viewer.show_stop_ocr(window, cx));
        assert!(asking(&view, cx));
        assert!(cx.update(|_, cx| (wait.poll)(cx)).is_none());

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.update(|_, cx| (wait.poll)(cx)).unwrap().is_err());
        assert!(commit.get().is_none() && untouched(&view, cx));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Records a result of OCR as the document's newest change.
    fn adopt(edits: &mut PilotEdit, dir: &std::path::Path, name: &str) {
        let revision = crate::engine::file_revision(&dir.join("sample.pdf")).unwrap();
        let basis = edits.ocr_basis().unwrap();
        let candidate = dir.join(name);
        std::fs::write(&candidate, format!("%PDF-1.4\n% {name}\n")).unwrap();
        let adopted = edits
            .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
            .unwrap();
        edits.ocr_adopted(adopted);
    }

    /// The document holds a change of its bytes with a highlight on top of it.
    fn change_bytes(dir: &std::path::Path, view: &Entity<Viewer>, cx: &mut VisualTestContext) {
        let source = dir.join("sample.pdf");
        let revision = crate::engine::file_revision(&source).unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let mut edits = PilotEdit::new(source, Some(store));
        edits.import(Vec::new(), &revision).unwrap();
        adopt(&mut edits, dir, "changed.pdf");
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

        // Another program changed the file, so the step is refused after it began. OCR goes on.
        read_text(&view, cx);
        step(false, cx);
        assert!(asking(&view, cx));
        std::fs::write(dir.join("sample.pdf"), b"%PDF-1.4\n% another program\n").unwrap();
        click("dialog-button-1", cx);
        cx.run_until_parked();
        assert!(!asking(&view, cx));
        assert!(untouched(&view, cx));
        assert_eq!(steps(cx), (true, true), "nothing was undone");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The Assistant is refused before the question, so no step of its waits behind it as the reader's.
    #[gpui::test]
    fn an_agents_undo_during_ocr_is_refused_without_a_question(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-agent-undo", cx);
        change_bytes(&dir, &view, cx);
        view.update_in(cx, |viewer, _, cx| viewer.history(false, cx));
        read_text(&view, cx);
        let run = view.update_in(cx, |viewer, window, cx| {
            viewer.agent_action("history.undo", &Default::default(), false, window, cx)
        });
        let Ok(crate::viewport::agent::Run::Done(answer)) = run else {
            panic!("refused at once");
        };
        assert_eq!(answer["reason"], "document-busy");
        view.update_in(cx, |viewer, window, cx| viewer.show_stop_ocr(window, cx));
        assert!(!asking(&view, cx) && untouched(&view, cx));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_scoped_history_question_expires_with_its_turn_or_document(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-scoped-history", cx);
        change_bytes(&dir, &view, cx);
        view.update_in(cx, |viewer, _, cx| viewer.history(false, cx));
        read_text(&view, cx);
        for stop in [true, false] {
            let (scopes, turn) = admitted(&view, cx);
            view.update_in(cx, |viewer, window, cx| {
                viewer.step_history(false, Some(turn), None, cx);
                viewer.show_stop_ocr(window, cx);
            });
            assert!(asking(&view, cx));
            if stop {
                scopes.revoke_session("reader");
            } else {
                highlight(&view, cx);
            }
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            assert!(!asking(&view, cx));
            assert!(untouched(&view, cx));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scoped_save_accepts_its_note_preparation(cx: &mut gpui::TestAppContext) {
        scoped_save_preparation(false, cx);
    }

    #[gpui::test]
    fn scoped_save_accepts_its_bookmark_preparation(cx: &mut gpui::TestAppContext) {
        scoped_save_preparation(true, cx);
    }

    fn scoped_save_preparation(bookmark: bool, cx: &mut gpui::TestAppContext) {
        use crate::viewport::tab::tests::PAGE;
        let (dir, view, cx) = editable_tab("scoped-save-preparation", cx);
        view.update_in(cx, |viewer, _, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.set_fake_publish_for_test();
            if bookmark {
                edits.import_metadata(crate::history::metadata::Metadata {
                    bookmarks: Some(vec![serde_json::json!({
                        "title": "Before", "pageIndex": 0, "items": []
                    })]),
                    ..Default::default()
                });
            }
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
        view.update_in(cx, |viewer, window, cx| {
            if bookmark {
                viewer.type_bookmark_title("Pending title", window, cx);
            } else {
                let note =
                    crate::pilot_edit::NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                viewer.restore_note_for_test(note, cx);
                viewer.type_note_for_test("Pending note", cx);
            }
        });
        cx.run_until_parked();
        let (_scopes, turn) = admitted(&view, cx);
        let mut wait = view.update_in(cx, |viewer, window, cx| {
            viewer.agent_save(&turn, window, cx)
        });
        cx.run_until_parked();
        assert!(cx.update(|_, cx| (wait.poll)(cx)).unwrap().is_ok());
        cx.read(|cx| {
            let viewer = view.read(cx);
            let edits = viewer.shared().unwrap().read(cx).edits.as_ref().unwrap();
            if bookmark {
                assert_eq!(
                    edits.metadata().bookmarks.as_ref().unwrap()[0]["title"],
                    "Pending title"
                );
            } else {
                assert!(
                    edits
                        .live()
                        .any(|note| note.fields["contents"] == "Pending note")
                );
            }
            assert!(viewer.editor.last_publish_target.is_some());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scoped_save_as_refuses_an_edit_after_its_preparation(cx: &mut gpui::TestAppContext) {
        use crate::viewport::tab::tests::PAGE;
        let (dir, view, cx) = editable_tab("scoped-save-as-preparation", cx);
        view.update_in(cx, |viewer, _, cx| {
            let note =
                crate::pilot_edit::NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
            viewer.restore_note_for_test(note, cx);
            viewer.type_note_for_test("Prepared note", cx);
        });
        cx.run_until_parked();
        let (_scopes, turn) = admitted(&view, cx);
        let mut wait = view.update_in(cx, |viewer, window, cx| {
            let crate::viewport::agent::Run::Wait(wait) = viewer
                .agent_action_for_turn(
                    "file.save_as",
                    &Default::default(),
                    false,
                    &turn,
                    window,
                    cx,
                )
                .unwrap()
            else {
                panic!("Save As must wait");
            };
            wait
        });
        assert!(
            cx.did_prompt_for_new_path(),
            "its own note commit is admitted"
        );
        highlight(&view, cx);
        cx.simulate_new_path_selection(|_| Some(dir.join("copy.pdf")));
        cx.run_until_parked();
        assert!(cx.update(|_, cx| (wait.poll)(cx)).unwrap().is_err());
        assert!(!dir.join("copy.pdf").exists());
        cx.read(|cx| assert_eq!(view.read(cx).editor.last_publish_target, None));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_undo_that_waited_does_not_take_a_newer_change(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-undo-late", cx);
        change_bytes(&dir, &view, cx);
        view.update_in(cx, |viewer, _, cx| viewer.history(false, cx));
        let ask = |cx: &mut VisualTestContext| {
            read_text(&view, cx);
            view.update_in(cx, |viewer, _, cx| viewer.history(false, cx));
            // The workspace answers `TabEvent::StopOcr` with this.
            view.update_in(cx, |viewer, window, cx| viewer.show_stop_ocr(window, cx));
            cx.run_until_parked();
            assert!(asking(&view, cx));
        };
        let generation = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let shared = view.read(cx).shared().unwrap().read(cx);
                shared.edits.as_ref().unwrap().generation()
            })
        };
        let answer = |cx: &mut VisualTestContext| {
            let before = generation(cx);
            click("dialog-button-1", cx);
            cx.run_until_parked();
            assert!(!asking(&view, cx));
            assert_eq!(generation(cx), before, "nothing was undone");
        };

        // Another view edits the document. OCR goes on.
        ask(cx);
        highlight(&view, cx);
        answer(cx);
        assert!(untouched(&view, cx));
        view.update_in(cx, |viewer, _, cx| viewer.history(false, cx));

        // A picture is being placed in another view, so the step cannot run. OCR goes on.
        ask(cx);
        let shared = cx.read(|cx| view.read(cx).shared().unwrap().clone());
        let picture = shared.update(cx, |shared, cx| {
            let generation = shared.generation;
            shared.reserve_picture(generation, cx).unwrap()
        });
        answer(cx);
        assert!(untouched(&view, cx));
        drop(picture);

        // The answer comes while the result is being stored. The result stays.
        ask(cx);
        shared.update(cx, |shared, _| shared.ocr.status = Status::Applying);
        answer(cx);
        cx.read(|cx| {
            let shared = shared.read(cx);
            assert!(shared.ocr.applying() && !shared.ocr.stopping && !shared.paging());
        });

        // OCR ends and adds its result.
        ask(cx);
        view.update_in(cx, |viewer, _, cx| {
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |shared, _| shared.ocr.status = Status::Idle);
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            adopt(&mut edits, &dir, "read.pdf");
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
        answer(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_answer_about_one_run_leaves_a_newer_one_alone(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-newer-run", cx);
        read_text(&view, cx);
        delete_first_page(&view, cx);
        assert!(asking(&view, cx));
        next_run(&view, cx);
        click("dialog-button-1", cx);
        assert!(untouched(&view, cx), "the newer run goes on");
        view.update_in(cx, |viewer, window, cx| viewer.show_stop_ocr(window, cx));
        assert!(asking(&view, cx), "it has its own question");
        click("dialog-button-1", cx);
        cx.read(|cx| assert!(!view.read(cx).ocr_reading(cx)));
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Quit did nothing and said nothing while the OCR dialog showed its own run.
    #[gpui::test]
    fn closing_with_the_ocr_dialog_open_asks_about_its_run(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-dialog-close", cx);
        read_text(&view, cx);
        for scope in [Scope::Tab, Scope::Quit] {
            view.update_in(cx, |viewer, window, cx| {
                viewer.dismiss(window, cx);
                viewer.open_ocr(window, cx);
                let dialog = viewer.controls.dialog.as_ref().unwrap();
                assert!(matches!(dialog.panel, Panel::Ocr(_)));
                let answers = Confirmations::default();
                let decision = viewer.may_close(scope, false, &answers, window, cx);
                assert_eq!(decision, Decision::Prompted);
                let Panel::ConfirmClose { changes, .. } =
                    &viewer.controls.dialog.as_ref().unwrap().panel
                else {
                    panic!("the question is open");
                };
                assert!(changes.without_save());
            });
        }
        assert!(untouched(&view, cx), "the run goes on until the answer");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// One question names both jobs, and an answer about one is no answer about the other.
    #[gpui::test]
    fn closing_during_ocr_and_cleanup_names_both(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-and-cleanup-close", cx);
        read_text(&view, cx);
        let close = |answers: &Confirmations, cx: &mut VisualTestContext| {
            view.update_in(cx, |viewer, window, cx| {
                viewer.may_close(Scope::Tab, false, answers, window, cx)
            })
        };
        let body = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let viewer = view.read(cx);
                let Panel::ConfirmClose { changes, .. } =
                    &viewer.controls.dialog.as_ref().unwrap().panel
                else {
                    panic!("the question is open");
                };
                (viewer.confirm_stop_copy(changes, cx).1, changes.clone())
            })
        };
        let mut answers = Confirmations::default();
        assert_eq!(close(&answers, cx), Decision::Prompted);
        let (one, changes) = body(cx);
        assert_eq!(one, "120 of 500 pages are done. Closing stops OCR.");
        answers.record(&changes);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        cx.update(|_, cx| {
            let shared = view.read(cx).shared().unwrap().clone();
            shared.update(cx, |shared, _| {
                shared.scan.begin_run(vec![1], Default::default());
            });
        });
        assert_eq!(close(&answers, cx), Decision::Prompted);
        let (both, changes) = body(cx);
        assert_eq!(
            both,
            "120 of 500 pages are done. Closing stops OCR. \
             0 of 1 pages are done. Closing stops the cleanup."
        );
        answers.record(&changes);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(close(&answers, cx), Decision::Ready);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_answer_about_a_queued_cleanup_is_none_about_the_next_one(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("queued-cleanup-close", cx);
        let page = crate::layout::PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        // Detection goes on, so each cleanup waits for it.
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().unwrap().clone();
            shared.update(cx, |shared, _| {
                let (basis, _) = shared.scan_basis().unwrap();
                shared.scan.begin(basis, 1);
            });
        });
        let mut answers = Confirmations::default();
        for _ in 0..2 {
            cx.update(|_, cx| {
                let shared = view.read(cx).shared().unwrap().clone();
                shared.update(cx, |shared, cx| {
                    shared.stop_scan_run(cx);
                    shared
                        .start_scan_run(None, [page].into(), view.downgrade(), None, cx)
                        .unwrap();
                    assert!(shared.scan.has_queued_run());
                });
            });
            let close = |answers: &Confirmations, cx: &mut VisualTestContext| {
                view.update_in(cx, |viewer, window, cx| {
                    viewer.may_close(Scope::Tab, false, answers, window, cx)
                })
            };
            assert_eq!(close(&answers, cx), Decision::Prompted);
            cx.read(|cx| {
                let dialog = view.read(cx).controls.dialog.as_ref().unwrap();
                let Panel::ConfirmClose { changes, .. } = &dialog.panel else {
                    panic!("the question is open");
                };
                answers.record(changes);
            });
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert_eq!(close(&answers, cx), Decision::Ready);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// OCR began in another pane while the file picker was open: the chosen destination waits for
    /// the answer.
    #[gpui::test]
    fn ocr_begun_during_the_file_picker_is_asked_about(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-during-picker", cx);
        let copy = dir.join("copy.pdf");
        let choose = |cx: &mut VisualTestContext| {
            view.update_in(cx, |viewer, window, cx| {
                viewer.save_guarded(Saving::SaveAs, window, cx)
            });
            cx.run_until_parked();
            assert!(cx.did_prompt_for_new_path(), "no OCR runs yet");
            read_text(&view, cx);
            cx.simulate_new_path_selection(|_| Some(copy.clone()));
            cx.run_until_parked();
            view.update_in(cx, |viewer, window, cx| viewer.show_stop_ocr(window, cx));
            assert!(asking(&view, cx));
            cx.read(|cx| assert_eq!(view.read(cx).editor.last_publish_target, None));
        };
        choose(cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(untouched(&view, cx));
        cx.read(|cx| assert_eq!(view.read(cx).editor.last_publish_target, None));

        // The run ends by itself.
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().unwrap().clone();
            shared.update(cx, |shared, _| shared.ocr.status = Status::Idle);
        });
        choose(cx);
        next_run(&view, cx);
        click("dialog-button-1", cx);
        assert!(untouched(&view, cx), "the newer run goes on");
        view.update_in(cx, |viewer, window, cx| viewer.show_stop_ocr(window, cx));
        assert!(asking(&view, cx), "it has its own question");
        click("dialog-button-1", cx);
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.ocr_reading(cx));
            assert_eq!(viewer.editor.last_publish_target, Some(Some(copy.clone())));
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn save_as_during_ocr_asks_only_when_the_file_is_chosen(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-save-as", cx);
        read_text(&view, cx);
        // A plain Save without a place of its own picks a file as well.
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().unwrap().clone();
            shared.update(cx, |shared, _| {
                shared.edits.as_ref().unwrap().set_unplaced();
            });
        });
        for (saving, choice) in [
            (Saving::Save, None),
            (Saving::SaveAs, None),
            (Saving::SaveAs, Some(dir.join("copy.pdf"))),
        ] {
            view.update_in(cx, |viewer, window, cx| {
                viewer.save_guarded(saving, window, cx)
            });
            cx.run_until_parked();
            assert!(cx.did_prompt_for_new_path());
            assert!(untouched(&view, cx));
            cx.simulate_new_path_selection(|_| choice.clone());
            cx.run_until_parked();
            view.update_in(cx, |viewer, window, cx| viewer.show_stop_ocr(window, cx));
            assert_eq!(asking(&view, cx), choice.is_some());
            assert!(untouched(&view, cx), "{choice:?}");
        }
        click("dialog-button-1", cx);
        cx.read(|cx| assert!(!view.read(cx).ocr_reading(cx)));
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_begun_during_the_unprotected_warning_is_asked_about(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-during-warning", cx);
        highlight(&view, cx);
        view.update_in(cx, |viewer, window, cx| {
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |shared, _| shared.protected = true);
            viewer.save_guarded(Saving::Save, window, cx);
            assert_eq!(viewer.unprotected_rows()[3], "continue");
        });
        read_text(&view, cx);
        view.update_in(cx, |viewer, window, cx| {
            viewer.unprotected_row(3, window, cx);
        });
        assert!(asking(&view, cx));
        assert!(untouched(&view, cx));
        cx.read(|cx| assert_eq!(view.read(cx).editor.last_publish_target, None));
        click("dialog-button-1", cx);
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.ocr_reading(cx));
            assert_eq!(viewer.editor.last_publish_target, Some(None));
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_save_on_close_asks_about_a_run_the_close_did_not_name(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-save-on-close", cx);
        let answer = Rc::new(Cell::new(None));
        let _events = cx.update(|_, cx| {
            let answer = answer.clone();
            cx.subscribe(&view, move |_, event: &TabEvent, _| match event {
                TabEvent::Cancelled(_) => answer.set(Some(false)),
                TabEvent::Discarded { .. } => answer.set(Some(true)),
                _ => {}
            })
        });
        highlight(&view, cx);
        read_text(&view, cx);
        let earlier = cx.read(|cx| view.read(cx).ocr_now(cx));
        next_run(&view, cx);
        // Another pane keeps the document, so the close named no run. Or it named an earlier one.
        for named in [None, earlier] {
            view.update_in(cx, |viewer, window, cx| {
                let changes = Changes {
                    jobs: named.into_iter().collect(),
                    ..Default::default()
                };
                viewer.save_and_close(Scope::Tab, changes, Saving::Save, window, cx);
            });
            cx.run_until_parked();
            assert!(asking(&view, cx));
            assert_eq!(answer.take(), None, "the close waits for the answer");
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert_eq!(answer.take(), Some(false), "nothing closes");
            assert!(untouched(&view, cx));
            cx.read(|cx| assert_eq!(view.read(cx).editor.last_publish_target, None));
        }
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
        click("dialog-button-1", cx);
        assert!(!asking(&view, cx), "that question named the run");
        cx.read(|cx| assert!(view.read(cx).editor.last_publish_target.is_some()));
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }
}
