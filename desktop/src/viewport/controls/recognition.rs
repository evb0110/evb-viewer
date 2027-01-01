//! What the views ask about a running recognition, and the question of a close that it outlives.
use super::Panel;
use crate::{ocr::session::Status, viewport::Viewer, workspace::close::Job};
use gpui::{Context, Window};

impl Viewer {
    pub(in crate::viewport) fn dismiss_obsolete_ocr(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(Panel::ConfirmClose {
            save: super::CloseSave::Recognition,
            changes,
            ..
        }) = self.controls.dialog.as_ref().map(|d| &d.panel)
            && self
                .ocr_now(cx)
                .is_none_or(|job| !changes.jobs.contains(&job))
        {
            self.dismiss(window, cx);
        }
    }

    /// OCR reads the text of this document now.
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ocr::run::Phase,
        pilot_edit::{NoteDrafts, PageOp},
        store::Store,
        viewport::tab::tests::editable_tab,
        viewport::{PilotEdit, TabEvent, controls::protected::Saving},
        workspace::close::{Confirmations, Decision, Scope},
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

    fn finish(view: &Entity<Viewer>, result: crate::ocr::run::Finish, cx: &mut VisualTestContext) {
        let shared = cx.read(|cx| view.read(cx).shared().unwrap().clone());
        shared.update(cx, |doc, cx| {
            let run = doc.ocr.run.clone().unwrap();
            doc.end_ocr(&run, result, 1, cx);
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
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
    fn a_page_change_during_ocr_starts_at_once_and_ocr_goes_on(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-page-change", cx);
        read_text(&view, cx);
        view.update_in(cx, |viewer, _, cx| {
            let generation = viewer.shown_generation();
            viewer.run_page_op(PageOp::Delete { pages: vec![0] }, generation, cx);
            assert!(viewer.shared().unwrap().read(cx).paging());
            assert!(viewer.ocr_reading(cx) && viewer.controls.dialog.is_none());
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn undo_and_redo_of_a_byte_change_run_during_ocr(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-undo", cx);
        change_bytes(&dir, &view, cx);
        read_text(&view, cx);
        // The highlight, then the bytes below it, and the bytes again.
        for (redo, steps) in [
            (false, (true, true)),
            (false, (false, true)),
            (true, (true, true)),
        ] {
            view.update_in(cx, |viewer, _, cx| viewer.history(redo, cx));
            cx.run_until_parked();
            cx.read(|cx| {
                let shared = view.read(cx).shared().unwrap().read(cx);
                let edits = shared.edits.as_ref().unwrap();
                assert_eq!((edits.can_undo(), edits.can_redo()), steps);
            });
            assert!(untouched(&view, cx));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The reader may take back a page change now, the Assistant may not.
    #[gpui::test]
    fn an_agents_undo_during_ocr_is_refused(cx: &mut gpui::TestAppContext) {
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
        assert!(untouched(&view, cx));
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

    fn install_pdf(
        dir: &std::path::Path,
        view: &Entity<Viewer>,
        cx: &mut VisualTestContext,
    ) -> Vec<u8> {
        let source = dir.join("sample.pdf");
        let original = crate::whiteboard::build_blank_pdf(4);
        std::fs::write(&source, &original).unwrap();
        let mut edits = PilotEdit::new(
            source.clone(),
            Some(Store::open(&dir.join("store")).unwrap()),
        );
        let revision = crate::engine::file_revision(&source).unwrap();
        edits.import(Vec::new(), &revision).unwrap();
        view.update_in(cx, |viewer, _, cx| {
            viewer.document.as_mut().unwrap().revision = revision.into();
            viewer.commit_edits(edits, cx);
        });
        original
    }

    #[gpui::test]
    fn save_once_after_failed_recognition_includes_later_edits(cx: &mut gpui::TestAppContext) {
        save_after_recognition(false, cx);
    }

    #[gpui::test]
    fn a_refused_label_does_not_strand_a_save_after_recognition(cx: &mut gpui::TestAppContext) {
        save_after_recognition(true, cx);
    }

    fn save_after_recognition(shaping: bool, cx: &mut gpui::TestAppContext) {
        use crate::{pilot_edit::NoteDraft, store::drill::testing, viewport::tab::tests::PAGE};
        let (dir, view, cx) = editable_tab(if shaping { "ocr-note" } else { "ocr-save" }, cx);
        let source = dir.join("sample.pdf");
        let original = install_pdf(&dir, &view, cx);
        read_text(&view, cx);
        for _ in 0..2 {
            view.update_in(cx, |viewer, window, cx| {
                viewer.save_guarded(Saving::Save, window, cx)
            });
        }
        assert!(untouched(&view, cx));
        let changed = [original.as_slice(), b"\n% later edit\n"].concat();
        let candidate = dir.join("changed.pdf");
        std::fs::write(&candidate, &changed).unwrap();
        view.update_in(cx, |viewer, window, cx| {
            if shaping {
                let mut label = NoteDraft::new(0, PAGE, [45., 200., 320., 260.], 22.).unwrap();
                label.text = "Temporary".into();
                viewer.edit_draft(label, window, cx);
                viewer.keep_note_open_then(window, cx, |_, _, _| panic!("stale command ran"));
                // The reader clears the box while its old text is shaped. The file edit
                // below invalidates that submission even with an engine available.
                viewer.type_note_for_test("", cx);
                assert!(viewer.editor.busy());
            }
            let (doc, mut edits) = viewer.edit_snapshot().unwrap();
            let basis = edits.ocr_basis().unwrap();
            let adopted = edits
                .adopt_ocr(
                    &basis,
                    &doc.revision,
                    &candidate,
                    &NoteDrafts::new(),
                    &|| false,
                )
                .unwrap();
            edits.ocr_adopted(adopted);
            viewer.commit_edits(edits, cx);
        });
        assert_eq!(std::fs::read(&source).unwrap(), original);
        let writes = Rc::new(Cell::new(0));
        let count = writes.clone();
        testing::on("s4-replaced", move || {
            count.set(count.get() + 1);
            Ok(())
        });
        let gate = cx.update(|_, cx| {
            cx.global::<crate::workspace::session::Session>()
                .readers
                .push_open_gate()
        });
        finish(
            &view,
            crate::ocr::run::Finish::Failed {
                code: "engine".into(),
                outline: Default::default(),
            },
            cx,
        );
        testing::clear();
        assert!(
            std::fs::read(&source).unwrap() == changed,
            "{}",
            cx.read(|cx| view.read(cx).editor_notice_for_test())
        );
        assert_eq!(writes.get(), 1);
        let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn replacing_the_ocr_save_keeps_the_new_files_witness(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("ocr-save-as", cx);
        let original = install_pdf(&dir, &view, cx);
        let first = dir.join("first.pdf");
        let last = dir.join("last.pdf");
        std::fs::write(&last, &original).unwrap();
        read_text(&view, cx);
        for target in [&first, &last] {
            view.update_in(cx, |viewer, window, cx| {
                viewer.save_guarded(Saving::SaveAs, window, cx)
            });
            cx.run_until_parked();
            assert!(cx.did_prompt_for_new_path());
            cx.simulate_new_path_selection(|_| Some(target.clone()));
            cx.run_until_parked();
            assert!(untouched(&view, cx));
            assert!(!first.exists());
            assert_eq!(std::fs::read(&last).unwrap(), original);
        }
        std::fs::write(&last, b"someone else's file").unwrap();
        finish(&view, crate::ocr::run::Finish::Cancelled, cx);
        assert!(!first.exists());
        assert_eq!(std::fs::read(&last).unwrap(), b"someone else's file");
        assert!(
            cx.did_prompt_for_new_path(),
            "{}",
            cx.read(|cx| view.read(cx).editor_notice_for_test())
        );
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        assert_eq!(std::fs::read(dir.join("sample.pdf")).unwrap(), original);
        assert!(cx.read(|cx| view.read(cx).shared().unwrap().read(cx).save_failed()));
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
        finish(&view, crate::ocr::run::Finish::Cancelled, cx);
        cx.read(|cx| assert!(view.read(cx).editor.last_publish_target.is_some()));
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }
}
