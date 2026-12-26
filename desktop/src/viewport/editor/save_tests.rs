use super::{Action, Command, FailedSave, NoteDraft, PilotEdit, Tool, Viewer};
use crate::pilot_edit::Saved;
use crate::shell::commands::Origin;
use crate::viewport::tab::tests::{PAGE, editable_tab, linked};
use std::fs;

#[gpui::test]
fn an_open_note_blocks_file_undo_but_allows_annotation_undo(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "history-with-linked-note");
    let (a, b, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.b.clone(), views.dir.clone())
    });
    let mut note = NoteDraft::sticky(3, PAGE, [30., 150.], "#ffd400").unwrap();
    note.text = "Keep this draft".into();
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.ocr_adopted(crate::pilot_edit::Adopted { after: 2 });
            edits
                .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                .unwrap();
            viewer.commit_edits(edits, cx);
        });
        b.update(cx, |viewer, cx| viewer.edit_draft(note.clone(), window, cx));
        a.update(cx, |viewer, cx| {
            viewer.history(false, cx);
            assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 0);
            viewer.history(false, cx);
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("errors.annotation.finishNote")
            );
            assert!(viewer.edit_snapshot().unwrap().1.can_undo());
        });
        assert_eq!(b.read(cx).note_draft(cx), Some(note));
    });
    fs::remove_dir_all(dir).unwrap();
}

/// No draft is written while a Save runs, so a crash would lose an Undo done meanwhile: every view waits.
#[gpui::test]
fn undo_waits_in_every_view_while_a_save_runs(cx: &mut gpui::TestAppContext) {
    use crate::history::ledger::Direction;
    let (views, cx) = linked(cx, "history-during-save");
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (
            views.a.clone(),
            views.b.clone(),
            views.shared.clone(),
            views.dir.clone(),
        )
    });
    let revision = crate::engine::file_revision(&dir.join("pages.pdf")).unwrap();
    let ticket = cx.update(|_, cx| {
        a.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.set_fake_publish_for_test();
            edits
                .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                .unwrap();
            viewer.commit_edits(edits, cx);
        });
        shared.update(cx, |doc, cx| {
            doc.begin_save(FailedSave::Save, &revision, [PAGE; 4].into(), cx)
                .unwrap()
                .unwrap()
        })
    });
    cx.update(|_, cx| {
        for view in [&a, &b] {
            view.update(cx, |viewer, cx| {
                viewer.history(false, cx);
                assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 1);
                assert_eq!(
                    viewer.editor.feedback_state().map(|n| n.key()),
                    Some("errors.annotation.historyBusy")
                );
            });
        }
        shared.update(cx, |doc, cx| {
            doc.finish_save(ticket.run(), cx).unwrap();
            let edits = doc.edits.as_mut().unwrap();
            assert!(edits.step(Direction::Undo, false).unwrap());
            assert_eq!(edits.live().count(), 0);
        });
    });
    fs::remove_dir_all(dir).unwrap();
}

/// A page operation cannot keep a stroke. It was drawn all the same and gone at the release.
#[gpui::test]
fn nothing_is_drawn_while_a_page_is_added(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("stroke-during-pages", cx);
    let bounds = crate::viewport::tab::tests::page_bounds(&view, cx).unwrap();
    let at = bounds.origin + gpui::point(gpui::px(40.), gpui::px(50.));
    let paging = |on: bool, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |viewer, _, _| {
            let edits = viewer.document.as_mut().unwrap().edits.as_mut().unwrap();
            edits.set_paging(on);
        });
    };
    for tool in [
        Tool::Draw,
        Tool::Shape(crate::viewport::figures::Figure::Line),
    ] {
        view.update_in(cx, |viewer, _, cx| viewer.arm(tool, cx));
        for held in [true, false] {
            paging(held, cx);
            view.update_in(cx, |viewer, _, _| {
                let taken = viewer.sketch_from(at) || viewer.stroke_from(at);
                assert!(taken, "the press is the tool's");
                let drawn = viewer.editor.stroke.is_some() || viewer.editor.sketch.is_some();
                assert_eq!(drawn, !held);
                viewer.editor.stroke = None;
                viewer.editor.sketch = None;
            });
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

/// Whoever writes with a pen does not wait for a Save: a stroke begun meanwhile stays, unsaved.
#[gpui::test]
fn a_stroke_drawn_while_a_save_runs_is_kept_for_the_next_save(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("stroke-during-save", cx);
    let bounds = crate::viewport::tab::tests::page_bounds(&view, cx).unwrap();
    let at = |x: f32, y: f32| bounds.origin + gpui::point(gpui::px(x), gpui::px(y));
    let draw = |y: f32, viewer: &mut crate::viewport::Viewer, cx: &mut gpui::Context<_>| {
        assert!(viewer.stroke_from(at(40., y)), "the pen draws");
        viewer.stroke_to(at(70., y + 20.));
        viewer.stroke_end(cx);
    };
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.set_fake_publish_for_test();
            viewer.commit_edits(edits, cx);
            viewer.arm(Tool::Draw, cx);
            draw(50., viewer, cx);
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
            assert!(viewer.editor.busy(), "the Save runs");
            draw(120., viewer, cx);
            assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 2);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            assert!(!viewer.editor.busy());
            assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 2);
            assert!(viewer.unsaved(cx), "the first Save did not take it");
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 2);
        assert!(!viewer.unsaved(cx), "the second Save did");
    });
    fs::remove_dir_all(dir).unwrap();
}

/// Undo of a change of the bytes runs on a worker: the view stays usable, no second step slips in, both
/// views follow, and an agent gets its answer when the step is done.
#[gpui::test]
fn a_file_step_runs_off_the_ui_thread_and_every_view_follows(cx: &mut gpui::TestAppContext) {
    use crate::{pilot_edit::NoteDrafts, store::Store};
    let (views, cx) = linked(cx, "history-file-step");
    let (a, b, shared, dir, log) = cx.read(|cx| {
        let views = views.read(cx);
        (
            views.a.clone(),
            views.b.clone(),
            views.shared.clone(),
            views.dir.clone(),
            views.log.clone(),
        )
    });
    let source = dir.join("pages.pdf");
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = Store::open(&dir.join("store")).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits.import(Vec::new(), &revision).unwrap();
    let basis = edits.ocr_basis().unwrap();
    let candidate = dir.join("candidate.pdf");
    fs::write(&candidate, b"%PDF-1.4\n% searchable\n").unwrap();
    let adopted = edits
        .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
        .unwrap();
    edits.ocr_adopted(adopted);
    let held = edits.clone();
    cx.update(|_, cx| a.update(cx, |viewer, cx| viewer.commit_edits(edits, cx)));
    cx.run_until_parked();

    let generation = cx.read(|cx| shared.read(cx).generation);
    // A worker holds the document's directory; the view does not wait for it.
    held.with_directory_held_for_test(|| {
        cx.update(|_, cx| {
            a.update(cx, |viewer, cx| viewer.history(false, cx));
            assert!(shared.read(cx).paging);
            b.update(cx, |viewer, cx| {
                viewer.history(false, cx);
                assert_eq!(
                    viewer.editor.feedback_state().map(|n| n.key()),
                    Some("errors.annotation.historyBusy")
                );
            });
        });
    });
    cx.run_until_parked();
    let steps = |cx: &mut gpui::VisualTestContext| {
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(!doc.paging);
            for view in [&a, &b] {
                let (_, edits) = view.read(cx).edit_snapshot().unwrap();
                assert_eq!(edits.generation(), doc.edits.as_ref().unwrap().generation());
                assert!(edits.editable());
            }
            let edits = doc.edits.as_ref().unwrap();
            (doc.generation, edits.can_undo(), edits.can_redo())
        })
    };
    assert_eq!(steps(cx), (generation + 1, false, true));
    // The view went on to read the new bytes, which this fixture has no engine for.
    assert_eq!(
        cx.read(|cx| a.read(cx).editor.feedback_state().map(|n| n.key())),
        Some("errors.save.reopenFailed")
    );
    let logged = crate::viewport::tab::tests::logged;
    assert_eq!(logged(&log, "tab-a", "undo").len(), 1);
    assert_eq!(logged(&log, "tab-b", "undo").len(), 0);

    let run = cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            viewer.agent_action("history.redo", &serde_json::Map::new(), false, window, cx)
        })
    });
    let Ok(crate::viewport::agent::Run::Change(mut wait, commit)) = run else {
        panic!("the agent waits for a file step");
    };
    assert!(cx.update(|_, cx| (wait.poll)(cx)).is_none());
    assert!(commit.get().is_none());
    // A second one meanwhile does not take the first one's change for its own.
    let second = cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            viewer.agent_action("history.redo", &serde_json::Map::new(), false, window, cx)
        })
    });
    assert!(!matches!(
        second,
        Ok(crate::viewport::agent::Run::Change(..))
    ));
    cx.run_until_parked();
    assert!(commit.get().is_some(), "the step tells what it changed");
    let answer = cx.update(|_, cx| (wait.poll)(cx)).unwrap().unwrap();
    assert_eq!(answer["canUndo"], true);
    assert_eq!(answer["canRedo"], false);
    assert_eq!(steps(cx), (generation + 2, true, false));
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn a_save_conflict_offers_save_as_and_cancel_keeps_the_edit(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("save-refusal", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            let (doc, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .highlight(
                    0,
                    doc.pages[0],
                    &[[20., 180., 100., 180., 20., 166., 100., 166.]],
                )
                .unwrap();
            viewer.commit_edits(edits, cx);
            viewer.save_refused(crate::engine::Error::new("conflict", "conflict"), cx);
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let toasts = view.read(cx).collect_toasts("tab-1", &view, cx);
        let action = toasts
            .into_iter()
            .find(|t| t.id.as_ref() == "viewer-editor-tab-1")
            .and_then(|t| {
                t.actions
                    .into_iter()
                    .find(|a| a.id.as_ref() == "save-refusal-as")
            })
            .expect("the conflict toast offers Save As");
        (action.on_click)(window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(viewer.edit_snapshot().unwrap().1.dirty());
        assert!(!viewer.editor.busy());
        assert_eq!(viewer.editor.notice, None);
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn save_as_answer_survives_the_same_document_reopening(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("save-as-after-reopen", cx);
    let path = dir.join("copy.pdf");
    for choice in [None, Some(path.clone())] {
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as(cx)));
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.update(|_, cx| view.update(cx, |viewer, _| viewer.document.as_mut().unwrap().id += 1));
        cx.simulate_new_path_selection(|_| choice.clone());
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.editor.busy());
            assert_eq!(viewer.editor.last_publish_target, choice.map(Some));
        });
    }
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn save_causes_have_messages_in_every_language(cx: &mut gpui::TestAppContext) {
    use crate::shell::catalog::{LANGUAGES, Strings};
    let (dir, view, cx) = editable_tab("save-languages", cx);
    cx.update(|_, cx| view.update(cx, leave_open_edit));
    for (code, suffix) in [
        ("conflict", "originalChanged"),
        ("file-busy", "fileBusy"),
        ("file-read-only", "fileReadOnly"),
        ("permission-denied", "permissionDenied"),
        ("working-copy-missing", "workingCopyMissing"),
        ("too-large", "tooLargeForEdit"),
    ] {
        let key = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.save_refused(crate::engine::Error::new(code, "untranslated"), cx);
                viewer.editor.notice.as_ref().unwrap().key()
            })
        });
        assert_eq!(key, format!("errors.save.{suffix}"));
        for (index, (locale, _)) in LANGUAGES.iter().enumerate() {
            let labels = Strings::new(index);
            for key in [key, "toolbar.saveAs"] {
                assert_ne!(labels.text(key), key, "{locale}");
                assert!(!labels.text(key).is_empty());
            }
        }
    }
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn save_and_non_annotation_feedback_do_not_open_edit_strip_or_stick_saved_notice(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("feedback-no-strip", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            // 1. Clean save (no-op) must not leave a stuck notice.
            viewer.publish(FailedSave::Save, cx);
            assert_eq!(
                viewer.editor.notice, None,
                "clean save must not leave status.allSaved stuck in editor.notice"
            );

            // 2. Save refusal routes to a toast with Save As action.
            viewer.save_refused(crate::engine::Error::new("conflict", "conflict"), cx);
            let toasts = viewer.collect_toasts("tab-1", &cx.entity(), cx);
            let toast = toasts
                .iter()
                .find(|t| t.id.as_ref() == "viewer-editor-tab-1")
                .expect("save refusal must produce a toast");
            assert!(
                toast
                    .actions
                    .iter()
                    .any(|a| a.id.as_ref() == "save-refusal-as"),
                "save conflict toast must offer Save As action"
            );

            // 3. Page-op progress and error feedback route to toast.
            viewer.editor.feedback_key("errors.pageOps.rotate");
            let toasts = viewer.collect_toasts("tab-1", &cx.entity(), cx);
            assert!(
                toasts
                    .iter()
                    .any(|t| t.id.as_ref() == "viewer-editor-tab-1"),
                "page-op error must surface via ToastHost"
            );
        });
    });
    let _ = fs::remove_dir_all(dir);
}

/// An edit that no file holds yet.
fn leave_open_edit(viewer: &mut Viewer, cx: &mut gpui::Context<Viewer>) {
    let (doc, mut edits) = viewer.edit_snapshot().unwrap();
    let quads = [[20., 180., 100., 180., 20., 166., 100., 166.]];
    edits.highlight(0, doc.pages[0], &quads).unwrap();
    viewer.commit_edits(edits, cx);
}

/// Save As and Repair also run without any edit: their failure must not speak of open changes, and with
/// one it must still say that the work is safe.
#[gpui::test]
fn a_failed_save_speaks_of_open_edits_only_where_there_are_some(cx: &mut gpui::TestAppContext) {
    use crate::engine::{Error, UserReason};
    let (dir, view, cx) = editable_tab("save-failure-open-edits", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            for open in [false, true] {
                if open {
                    leave_open_edit(viewer, cx);
                }
                for code in [
                    "publication",
                    "uncertain",
                    "signed-original",
                    "incomplete-original",
                    "name-taken",
                    "reserved-target",
                    "native-failure",
                    "too-large",
                    "conflict",
                    "working-copy-missing",
                    "unheard-of",
                ] {
                    let error = match code {
                        "uncertain" => Error::new("publication", "")
                            .with_reason(UserReason::PublicationUncertain),
                        code => Error::new(code, ""),
                    };
                    viewer.save_refused_intent(error, FailedSave::Repair, cx);
                    let toast = viewer
                        .collect_toasts("t", &cx.entity(), cx)
                        .into_iter()
                        .find(|t| t.id.as_ref() == "viewer-editor-t")
                        .unwrap();
                    let told = ["Your edits", "Your changes", "these changes"]
                        .iter()
                        .any(|words| toast.title.contains(words));
                    assert_eq!(told, open, "{code}: {}", toast.title);
                }
            }
        });
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn an_unexplained_save_failure_says_the_changes_are_safe_and_offers_save_as(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("save-other-failure", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            leave_open_edit(viewer, cx);
            viewer.save_refused(crate::engine::Error::new("unheard-of", "SENTINEL"), cx);
            let toast = viewer
                .collect_toasts("t", &cx.entity(), cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-editor-t")
                .unwrap();
            assert_eq!(
                toast.title.as_ref(),
                "Could not save. Try Save As in another folder. Your edits are still open."
            );
            assert!(
                toast
                    .actions
                    .iter()
                    .any(|a| a.id.as_ref() == "save-refusal-as")
            );
        });
    });
    let _ = fs::remove_dir_all(dir);
}

/// A Save As that failed leaves the document with its own file: the next Save writes that one, whatever the
/// failure was, and touches nothing at the other name.
#[gpui::test]
fn a_save_after_a_failed_save_as_writes_the_documents_own_file(cx: &mut gpui::TestAppContext) {
    use crate::store::directory::{Change, DocumentDirectory, Init, Mutation, Name};
    use crate::store::drill::{Forced, testing as hooks};
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document, session::Session};
    use gpui::AppContext as _;
    use std::io;

    const EDIT: &[u8] = b"\n% edit\n%%EOF\n";
    // The store takes the real path of a linked folder, as a Mac's temporary folder is one.
    let dir = crate::store::testing::scratch("save-after-failed-save-as");
    let dir = crate::store::fsio::resolve_destination(&dir).unwrap();
    let original = crate::whiteboard::build_blank_pdf(4);
    let edited = [original.as_slice(), EDIT].concat();
    let root = dir.join("store");
    let store = crate::store::Store::open(&root).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        let settings = cx.global_mut::<crate::shell::settings::Settings>();
        settings.active.optimize_pdf_on_save_as = false;
    });
    let disk_full: fn() -> io::Error = || io::ErrorKind::StorageFull.into();
    let interrupted: fn() -> io::Error = || io::Error::other(Forced);
    // The last one fails after the copy is in place: nobody can tell the reader whether it was written.
    for (case, folder, fault, copied) in [
        ("refused", &root, None, false),
        ("disk-full", &dir, Some(("s3-copied", disk_full)), false),
        ("uncertain", &dir, Some(("s4-replaced", interrupted)), true),
    ] {
        let source = dir.join(format!("{case}.pdf"));
        let copy = folder.join(format!("{case}-copy.pdf"));
        fs::write(&source, &original).unwrap();
        let mut directory = DocumentDirectory::create(
            &store,
            Name::File("sample.pdf"),
            Some(case.into()),
            Init::Destination(&source),
        )
        .unwrap();
        directory
            .mutate(None, Mutation::new(Change::Append(EDIT)))
            .unwrap();
        drop(directory);
        let directory = DocumentDirectory::open(&store, case).unwrap();
        let (edits, notes) =
            PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
        let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let shared = document::recovered(source.clone(), edits, notes, cx);
            let view = cx.new(|cx| {
                let mut viewer = test_tab(case, shared, &grant, window, cx);
                viewer.document.as_mut().unwrap().revision = "".into();
                viewer
            });
            crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
        });
        let view = cx.update(|_, cx| host.read(cx).viewer());
        cx.refresh().unwrap();
        cx.run_until_parked();
        let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

        if let Some((point, error)) = fault {
            hooks::on(point, move || Err(error()));
        }
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as(cx)));
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(copy.clone()));
        cx.run_until_parked();
        hooks::clear();
        cx.read(|cx| {
            let shared = view.read(cx).shared().unwrap().read(cx);
            assert!(shared.save_failed() && shared.dirty(), "{case}");
            assert_eq!(shared.destination(), source, "{case}");
        });
        assert_eq!(fs::read(&source).unwrap(), original, "{case}");
        assert_eq!(copy.exists(), copied, "{case}");

        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save(cx)));
        cx.run_until_parked();
        assert!(!cx.did_prompt_for_new_path(), "{case}");
        assert_eq!(fs::read(&source).unwrap(), edited, "{case}");
        assert_eq!(copy.exists(), copied, "{case}");
        cx.read(|cx| {
            let shared = view.read(cx).shared().unwrap().read(cx);
            assert!(!shared.save_failed() && !shared.dirty(), "{case}");
            assert_eq!(shared.destination(), source, "{case}");
        });
        // Opening the saved file would start a real reader, whose thread this test's scheduler does not allow.
        let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

/// Without changes there is nothing to write to the document's own file, so the next Save only ends the
/// failure. It neither asks for a name nor writes at the one that failed.
#[gpui::test]
fn a_save_after_a_failed_save_as_of_an_unchanged_document_writes_nothing(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("failed-save-as-unchanged", cx);
    let path = dir.join("copy.pdf");
    for another_program in [false, true] {
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as(cx)));
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).shared().unwrap().read(cx).save_failed()));
        assert!(!path.exists());
        if another_program {
            fs::write(&path, b"new file").unwrap();
        }
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.editor.last_publish_target = None;
                viewer.save(cx);
            });
        });
        cx.run_until_parked();
        assert!(!cx.did_prompt_for_new_path());
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.editor.last_publish_target, None);
            assert!(!viewer.shared().unwrap().read(cx).save_failed());
        });
        assert_eq!(path.exists(), another_program);
    }
    assert_eq!(fs::read(&path).unwrap(), b"new file");
    fs::remove_dir_all(dir).unwrap();
}

/// Some volumes cannot tell when a file last changed, and a sync program can keep moving that time. The reader is
/// asked again at most once.
#[gpui::test]
fn save_as_does_not_ask_for_ever_without_a_usable_change_time(cx: &mut gpui::TestAppContext) {
    use crate::store::drill::{Forced, testing as hooks};
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document::SharedDocument, session::Session};
    use gpui::AppContext as _;
    use std::io;

    let dir = crate::store::testing::scratch("save-as-change-time");
    let source = dir.join("sample.pdf");
    let original = crate::whiteboard::build_blank_pdf(4);
    fs::write(&source, &original).unwrap();
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        let settings = cx.global_mut::<crate::shell::settings::Settings>();
        settings.active.optimize_pdf_on_save_as = false;
    });
    for moves in [false, true] {
        let copy = dir.join(format!("copy-{moves}.pdf"));
        fs::write(&copy, b"approved").unwrap();
        let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
        let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let shared =
                cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx));
            let view = cx.new(|cx| {
                let mut viewer = test_tab("save-as-change-time", shared, &grant, window, cx);
                viewer.document.as_mut().unwrap().revision = revision.clone().into();
                viewer
            });
            crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
        });
        let view = cx.update(|_, cx| host.read(cx).viewer());
        cx.refresh().unwrap();
        cx.run_until_parked();
        let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

        let target = copy.clone();
        hooks::on("change-time", move || {
            if !moves {
                return Err(io::Error::other(Forced));
            }
            if fs::read(&target)? != b"approved" {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            let file = fs::File::options().write(true).open(&target)?;
            file.set_modified(file.metadata()?.modified()?)
        });
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as(cx)));
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(copy.clone()));
        cx.run_until_parked();
        assert_eq!(cx.did_prompt_for_new_path(), moves);
        if moves {
            assert_eq!(fs::read(&copy).unwrap(), b"approved");
            cx.simulate_new_path_selection(|_| Some(copy.clone()));
            cx.run_until_parked();
            assert!(!cx.did_prompt_for_new_path());
        }
        hooks::clear();
        assert_eq!(fs::read(&copy).unwrap(), original);
        // Opening the copy would start a real reader, whose thread this test's scheduler does not allow.
        let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_save_that_lost_the_files_own_rights_says_so(cx: &mut gpui::TestAppContext) {
    use crate::shell::catalog::{LANGUAGES, Strings};
    let (views, cx) = linked(cx, "save-lost-rights");
    let (view, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.shared.clone(), views.dir.clone())
    });
    cx.update(|_, cx| {
        shared.update(cx, |doc, cx| {
            let edits = doc.edits.as_mut().unwrap();
            edits.fake_publish_as_for_test(|| crate::pilot_edit::Saved::LostRights);
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            let mut edits = viewer.edit_snapshot().unwrap().1;
            edits
                .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                .unwrap();
            viewer.commit_edits(edits, cx);
            viewer.save(cx);
        });
    });
    cx.run_until_parked();
    let key = "errors.save.savedLostRights";
    cx.update(|_, cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.editor.feedback_state().map(|n| n.key()), Some(key));
        // It stays until the reader closes it.
        assert!(viewer.editor.feedback_persistent_warning());
        let toasts = viewer.collect_toasts("tab-1", &view, cx);
        let shown = toasts
            .iter()
            .filter(|t| t.id.as_ref() == "viewer-editor-tab-1");
        assert_eq!(shown.count(), 1);
    });
    let texts: std::collections::HashSet<_> = (0..LANGUAGES.len())
        .map(|index| Strings::new(index).text(key).to_owned())
        .collect();
    assert_eq!(texts.len(), LANGUAGES.len());
    assert!(!texts.contains(key));
    fs::remove_dir_all(dir).unwrap();
}

/// Bookmarks recovered after a crash, on a PDF whose own cannot be read: Save says that they are not in the
/// file, and a close that follows leaves them stored without asking again.
#[gpui::test]
fn a_close_after_a_save_keeps_recovered_bookmarks_it_could_not_write(
    cx: &mut gpui::TestAppContext,
) {
    close_after_a_save_that_left_bookmarks(cx, "save-leaves-recovered", false, || Saved::Done);
}

/// With newer work the close asks, and the answer counts for the bookmarks too.
#[gpui::test]
fn newer_work_after_such_a_save_is_asked_about(cx: &mut gpui::TestAppContext) {
    close_after_a_save_that_left_bookmarks(cx, "save-leaves-recovered-newer", true, || Saved::Done);
}

/// What else the Save has to say does not hide it: the close asks nothing here either.
#[gpui::test]
fn a_save_with_another_notice_still_tells_of_the_bookmarks(cx: &mut gpui::TestAppContext) {
    close_after_a_save_that_left_bookmarks(cx, "save-leaves-recovered-rights", false, || {
        Saved::LostRights
    });
}

fn close_after_a_save_that_left_bookmarks(
    cx: &mut gpui::TestAppContext,
    name: &str,
    newer: bool,
    outcome: fn() -> Saved,
) {
    use crate::{
        history::metadata::Recovered,
        workspace::{
            checkpoint::holds_unsaved_work,
            close::{Confirmations, Decision, Scope},
        },
    };
    let (views, cx) = linked(cx, name);
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (
            views.a.clone(),
            views.b.clone(),
            views.shared.clone(),
            views.dir.clone(),
        )
    });
    let source = dir.join("pages.pdf");
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    let mut edits = PilotEdit::new(source, Some(store.clone()));
    edits.import(Vec::new(), &revision).unwrap();
    edits.recover_metadata_for_test(Recovered {
        bookmarks: Some(vec![serde_json::json!({"title": "Mine", "items": []})]),
        ..Recovered::default()
    });
    edits.import_metadata(Default::default());
    edits.fake_publish_as_for_test(outcome);
    let permit = std::sync::Arc::new(());
    let id = edits
        .clone()
        .store_drafts(
            &revision,
            &Default::default(),
            &std::sync::Arc::downgrade(&permit),
        )
        .unwrap()
        .unwrap();
    cx.update(|_, cx| a.update(cx, |viewer, cx| viewer.commit_edits(edits, cx)));
    cx.run_until_parked();

    let ask = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                let answers = Confirmations::default();
                let decision = viewer.may_close(Scope::Tab, false, &answers, window, cx);
                viewer.dismiss(window, cx);
                decision
            })
        })
    };
    // Before any Save the reader is asked.
    assert_eq!(ask(cx), Decision::Prompted);
    let before = cx.read(|cx| a.read(cx).agent_tab(cx));
    assert!(
        cx.read(|cx| a.read(cx).agent_repaired(&before, cx))
            .is_err()
    );
    cx.update(|_, cx| a.update(cx, |viewer, cx| viewer.save(cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = a.read(cx);
        let told = viewer.editor.feedback_state().map(|n| n.key());
        let other = (outcome() == Saved::LostRights).then_some("errors.save.savedLostRights");
        assert_eq!(told, other);
        let toasts = viewer.collect_toasts("tab-1", &a, cx);
        let shown = |id: &str| toasts.iter().any(|toast| toast.id.as_ref() == id);
        assert!(shown("viewer-recovered-tab-1"));
        assert_eq!(shown("viewer-editor-tab-1"), other.is_some());
        // An assistant that waits for a repair Save learns the same.
        assert!(viewer.agent_tab(cx).dirty);
        let answer = viewer.agent_repaired(&before, cx).unwrap();
        assert_eq!(answer["recoveredChangesNotWritten"], true);
    });
    assert_eq!(ask(cx), Decision::Ready);
    if newer {
        cx.update(|_, cx| {
            shared.update(cx, |doc, _| {
                let edits = doc.edits.as_mut().unwrap();
                edits.accept_sticky(sticky("Newer")).unwrap();
            });
        });
        assert_eq!(ask(cx), Decision::Prompted);
    }
    cx.update(|_, cx| {
        for view in [&a, &b] {
            view.update(cx, |viewer, cx| viewer.close_confirmed(cx));
        }
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| shared.read(cx).views()), 0);
    assert_eq!(holds_unsaved_work(store.root(), &id), !newer);
    fs::remove_dir_all(dir).unwrap();
}

fn sticky(text: &str) -> NoteDraft {
    let mut draft = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
    draft.text = text.into();
    draft
}

#[gpui::test]
fn draft_commands_use_the_owning_tabs_dot_and_submit_one_shared_edit(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "linked-draft-save");
    let (a, b, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.b.clone(), views.dir.clone())
    });
    let save = Action::Reader(Command::Save);
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            viewer.edit_draft(sticky("Second view"), window, cx)
        });
        for (tab, dirty) in [(&a, false), (&b, true)] {
            let viewer = tab.read(cx);
            let focus = viewer.focus_state(window, cx);
            assert_eq!(viewer.unsaved(cx), dirty);
            assert_eq!(focus.dirty, dirty, "status and tab dot disagree");
            assert_eq!(save.state(focus).enabled, dirty);
        }
        a.update(cx, |viewer, cx| {
            viewer.run_action(save, Origin::Menu, window, cx)
        });
        assert_eq!(a.read(cx).editor.last_publish_target, None);
        b.update(cx, |viewer, cx| {
            viewer.run_action(save, Origin::Keyboard, window, cx)
        });
        // This inert reader has no on-disk store. Check the edit handed to Save.
        assert_eq!(b.read(cx).editor.last_publish_target, Some(None));
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(a.read(cx).note_draft(cx).is_none());
        // N6: Save keeps the note open on its owning tab with clean draft state.
        assert_eq!(b.read(cx).note_draft(cx).unwrap().text, "Second view");
        assert!(b.read(cx).unsaved_note_draft(cx).is_none());
        for tab in [&a, &b] {
            let viewer = tab.read(cx);
            let mut edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(edits.live().count(), 1);
            assert_eq!(
                edits.live().next().unwrap().fields["contents"],
                "Second view"
            );
            assert!(edits.undo() && !edits.can_undo());
            assert_eq!(edits.live().count(), 0);
        }
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn draft_commands_keep_a_refused_comment_and_do_not_publish(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("draft-comment-refused", cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let mut edits = viewer.edit_snapshot().unwrap().1;
            let id = edits
                .markup(
                    "Highlight",
                    0,
                    PAGE,
                    &[[20., 180., 100., 180., 20., 166., 100., 166.]],
                    "#ffdf40",
                    0.5,
                )
                .unwrap();
            let mut note = NoteDraft::editing(edits.get(&id).unwrap()).unwrap();
            note.text = "Keep this comment".into();
            // The other view removed the markup while its comment was being written.
            edits.remove(&id).unwrap();
            viewer.commit_edits(edits, cx);
            viewer.edit_draft(note, window, cx);
            viewer.run_action(Action::Reader(Command::Save), Origin::Toolbar, window, cx);
            assert_eq!(viewer.note_draft(cx).unwrap().text, "Keep this comment");
            assert!(viewer.editor.draft_focus(cx).unwrap().is_focused(window));
            assert_eq!(
                viewer.editor.notice.as_ref().map(|n| n.key()),
                Some("errors.annotation.gone")
            );
            assert_eq!(viewer.editor.last_publish_target, None);
        })
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn draft_commands_drop_an_empty_label_and_commit_before_a_tool_or_page_turn(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let (dir, view, cx) = editable_tab("draft-page-turn", cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let empty = NoteDraft::new(0, PAGE, [20., 80., 200., 120.], 22.).unwrap();
            viewer.edit_draft(empty, window, cx);
            let focus = viewer.focus_state(window, cx);
            assert!(!viewer.unsaved(cx));
            assert!(!focus.dirty);
            assert!(!Action::Reader(Command::Save).state(focus).enabled);
            for action in [
                Action::Reader(Command::PageNavigation),
                Action::NextPage,
                Action::Draw,
                Action::Reader(Command::Print),
                Action::Find,
            ] {
                assert!(action.state(focus).enabled, "{action:?}");
            }
            assert!(!Action::PreviousPage.state(focus).enabled);
            viewer.run_action(Action::Find, Origin::Menu, window, cx);
            assert!(!viewer.unsaved(cx));
            assert!(!viewer.editor.composing());
            assert_eq!(viewer.editor.last_publish_target, None);
            viewer.edit_draft(sticky("Before drawing"), window, cx);
            assert!(viewer.unsaved(cx));
            assert!(
                Action::Reader(Command::Save)
                    .state(viewer.focus_state(window, cx))
                    .enabled
            );
            viewer.run_action(Action::Draw, Origin::Menu, window, cx);
            assert_eq!(viewer.editor.tool, Some(Tool::Draw));
            assert!(!viewer.editor.composing());
            viewer.edit_draft(sticky("Before moving"), window, cx);
            let focus = viewer.focus_state(window, cx);
            assert!(!Action::Reader(Command::Undo).state(focus).enabled);
            viewer.run_action(Action::NextPage, Origin::Toolbar, window, cx);
            assert_eq!(viewer.page, 2);
            assert!(!viewer.editor.composing());
            assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 2);
        })
    });
    fs::remove_dir_all(dir).unwrap();
}

/// Both views actually reopen each saved revision. A second Save from the
/// draft owner must include the label once without reverting the first edit.
#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn draft_commands_save_from_a_sibling_keeps_the_focused_label_on_the_new_revision(
    cx: &mut gpui::TestAppContext,
) {
    use crate::{engine, store::Store, viewport::page_boxes_from_sizes};

    let (views, cx) = linked(cx, "draft-sibling-save");
    let (a, b, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.b.clone(), views.dir.clone())
    });
    let path = dir.join("pages.pdf");
    fs::copy("tests/fixtures/print/marked-two-page.pdf", &path).unwrap();
    let revision = engine::file_revision(&path).unwrap();
    let pages = page_boxes_from_sizes(&engine::read_page_sizes(&path).unwrap());
    let mut edits = PilotEdit::new(path.clone(), Some(Store::open(&dir.join("store")).unwrap()));
    edits
        .import(PilotEdit::read_annotations(&path).unwrap(), &revision)
        .unwrap();
    edits.accept_sticky(sticky("Already committed")).unwrap();
    cx.update(|_, cx| {
        for tab in [&a, &b] {
            tab.update(cx, |viewer, _| {
                let doc = viewer.document.as_mut().unwrap();
                doc.revision = revision.clone().into();
                doc.pages = pages.clone();
            });
        }
        a.update(cx, |viewer, cx| viewer.commit_edits(edits, cx));
    });
    let mut draft = NoteDraft::new(0, pages[0], [55., 255., 355., 315.], 22.).unwrap();
    draft.text = "Still typing".into();
    // Keep the real writer but register each revision with an inert reader
    // before either tab reopens it on GPUI's single-threaded test scheduler.
    let _readers = cx.update(|_, cx| {
        let shared = views.read(cx).shared.clone();
        let mut opened = Vec::new();
        cx.observe(&shared, move |shared, cx| {
            let doc = shared.read(cx);
            if doc.generation > opened.len() as u64 {
                opened.push(
                    cx.global::<crate::workspace::session::Session>()
                        .readers
                        .inert_pdf_pages(doc.view_path(), pages.clone()),
                );
            }
        })
    });
    let save = Action::Reader(Command::Save);
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            viewer.edit_draft(draft.clone(), window, cx)
        });
        a.update(cx, |viewer, cx| {
            viewer.run_action(save, Origin::Toolbar, window, cx)
        });
    });
    cx.run_until_parked();
    let first = engine::file_revision(&path).unwrap();
    assert_ne!(first, revision);
    let saved = PilotEdit::read_annotations(&path).unwrap();
    assert_eq!(saved.len(), 3);
    assert!(saved.iter().any(|e| {
        e.fields
            .get("contents")
            .is_some_and(|v| v == "Already committed")
    }));
    cx.update(|window, cx| {
        assert!(!a.read(cx).unsaved(cx));
        b.update(cx, |viewer, cx| {
            assert_eq!(viewer.document.as_ref().unwrap().revision.as_ref(), first);
            assert_eq!(viewer.note_draft(cx), Some(draft));
            assert!(viewer.editor.draft_focus(cx).unwrap().is_focused(window));
            assert!(viewer.unsaved(cx));
            viewer.run_action(save, Origin::Keyboard, window, cx);
            assert!(viewer.editor.busy());
            assert_eq!(viewer.editor.last_publish_target, None);
        });
    });
    cx.run_until_parked();
    let saved = PilotEdit::read_annotations(&path).unwrap();
    assert_eq!(saved.len(), 4);
    assert!(
        saved
            .iter()
            .any(|e| e.fields.get("text").is_some_and(|v| v == "Still typing"))
    );
    cx.read(|cx| {
        for tab in [&a, &b] {
            let viewer = tab.read(cx);
            assert!(!viewer.unsaved(cx));
            let mut edits = viewer.edit_snapshot().unwrap().1;
            assert!(edits.undo());
            assert_eq!(edits.live().count(), 3);
        }
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn draft_commands_do_not_run_after_a_history_change_or_close(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "pending-draft-command");
    let (a, b, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.b.clone(), views.dir.clone())
    });
    let mut label = NoteDraft::new(0, PAGE, [45., 200., 320., 260.], 22.).unwrap();
    label.text = "In progress".into();
    let save = Action::Reader(Command::Save);
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            viewer.edit_draft(label.clone(), window, cx);
            viewer.run_action(save, Origin::Keyboard, window, cx);
            assert!(viewer.editor.busy());
        });
        // The worker cannot return to this view until the update ends.
        a.update(cx, |viewer, cx| {
            let mut edits = viewer.edit_snapshot().unwrap().1;
            edits.accept_sticky(sticky("Newer edit")).unwrap();
            viewer.commit_edits(edits, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            assert!(!viewer.editor.busy());
            assert_eq!(viewer.editor.last_publish_target, None);
            assert_eq!(viewer.note_draft(cx), Some(label));
            assert!(viewer.editor.draft_focus(cx).unwrap().is_focused(window));
            assert!(viewer.editor.notice.is_some());
            assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 1);
            viewer.run_action(save, Origin::Keyboard, window, cx);
            assert!(viewer.editor.busy());
            viewer.close_confirmed(cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(b.read(cx).editor.last_publish_target, None);
        assert_eq!(a.read(cx).edit_snapshot().unwrap().1.live().count(), 1);
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn draft_commands_cancel_a_close_if_submission_is_already_busy(cx: &mut gpui::TestAppContext) {
    use crate::viewport::TabEvent;
    use crate::workspace::close::{Changes, Scope};

    let (dir, view, cx) = editable_tab("draft-busy-close", cx);
    let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = cancelled.clone();
    let _events = cx.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &TabEvent, _| {
            if matches!(event, TabEvent::Cancelled(Scope::Tab)) {
                observed.set(true);
            }
        })
    });
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.edit_draft(sticky("Keep typing"), window, cx);
            viewer.editor.set_busy_for_test(true);
            viewer.save_and_close(Scope::Tab, Changes::default(), window, cx);
            assert!(viewer.editor.busy());
            assert_eq!(viewer.note_draft(cx).unwrap().text, "Keep typing");
            assert!(viewer.editor.last_publish_target.is_none());
        })
    });
    cx.run_until_parked();
    assert!(cancelled.get(), "a pending close still waits for a Save");
    fs::remove_dir_all(dir).unwrap();
}

/// A label being shaped loses its draft, then a later close begins: the old worker ends neither it
/// nor the work under way.
#[gpui::test]
fn a_dropped_label_commit_never_cancels_a_later_close(cx: &mut gpui::TestAppContext) {
    use crate::viewport::TabEvent;
    use crate::workspace::close::{Changes, Scope};

    let (dir, view, cx) = editable_tab("stale-label-close", cx);
    let cancelled = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = cancelled.clone();
    let _events = cx.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &TabEvent, _| {
            if let TabEvent::Cancelled(scope) = event {
                observed.borrow_mut().push(*scope);
            }
        })
    });
    for way in ["removed", "taken by another view", "document closed"] {
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let mut label = NoteDraft::new(0, PAGE, [45., 200., 320., 260.], 22.).unwrap();
                label.text = "In progress".into();
                viewer.edit_draft(label.clone(), window, cx);
                viewer.save_and_close(Scope::Tab, Changes::default(), window, cx);
                assert!(viewer.editor.busy(), "the label is being shaped");
                assert!(viewer.controls.closing.is_some());
                match way {
                    "removed" => viewer.close_draft_silently(cx),
                    "document closed" => viewer.close(cx),
                    _ => {
                        let shared = viewer.shared().unwrap().clone();
                        shared.update(cx, |doc, cx| doc.edit_note("another", label, cx));
                    }
                }
            })
        });
        // The worker has not returned yet.
        view.update_in(cx, |viewer, _, _| {
            assert!(viewer.editor.draft.is_none(), "{way}");
            viewer.controls.closing = Some((Scope::Window, Changes::default()));
            viewer.editor.set_busy_for_test(true);
        });
        cx.run_until_parked();
        view.update_in(cx, |viewer, _, _| {
            let later = viewer.controls.closing.take();
            assert!(
                matches!(later, Some((Scope::Window, _))),
                "{way}: the later close still waits"
            );
            assert!(viewer.editor.busy(), "{way}: the later work still runs");
            viewer.editor.set_busy_for_test(false);
        });
        assert!(
            matches!(cancelled.take()[..], [Scope::Tab]),
            "{way}: only the close that waited on the label is cancelled"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn open_note_and_label_unsaved_tracks_real_changes_undo_style_place_and_backup(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::grant::Grant;
    use crate::history::annotations::{Entity, Identity, Kind};
    use crate::store::{Store, directory::DocumentDirectory};
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::document::SharedDocument;
    use gpui::AppContext as _;
    use serde_json::json;

    let dir = crate::store::testing::scratch("open-note-unsaved");
    let path = dir.join("sample.pdf");
    fs::write(&path, b"%PDF-1.4\n").unwrap();
    let grant = Grant::acquire(path.clone()).unwrap();
    let store = Store::open(&dir.join("store")).unwrap();
    let revision = crate::engine::file_revision(&path).unwrap();

    let saved_note = Entity {
        identity: Identity {
            id: "saved-note-1".into(),
            pdf_ref: Some("pdf-note-1".into()),
        },
        kind: Kind::Note,
        page_index: 0,
        revision: 0,
        persisted_revision: 0,
        deleted: false,
        author: Some("Reviewer".into()),
        materialized: false,
        image_data: None,
        fields: json!({
            "contents": "Original note",
            "position": { "left": 0.1, "top": 0.15, "width": 0.04, "height": 0.04 },
            "color": "#ffd400",
            "open": false,
        })
        .as_object()
        .unwrap()
        .clone(),
    };
    let saved_label = Entity {
        identity: Identity {
            id: "saved-label-1".into(),
            pdf_ref: Some("pdf-label-1".into()),
        },
        kind: Kind::TextBox,
        page_index: 0,
        revision: 0,
        persisted_revision: 0,
        deleted: false,
        author: Some("Reviewer".into()),
        materialized: false,
        image_data: None,
        fields: json!({
            "text": "Original label",
            "rect": { "left": 0.1, "top": 0.3, "width": 0.3, "height": 0.08 },
            "fontSize": 14.0,
            "color": "#111827",
            "rotation": 0,
        })
        .as_object()
        .unwrap()
        .clone(),
    };
    let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
    edits
        .import(vec![saved_note.clone(), saved_label.clone()], &revision)
        .unwrap();
    install(cx, Some(dir.clone()), Some(store.clone()));
    cx.update(crate::field::install);
    let (shared, view, cx) = {
        let shared = cx.update(|cx| {
            let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
            crate::workspace::session::register(&shared, cx);
            shared
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| test_tab("tab-1", shared.clone(), &grant, window, cx));
        (shared, view, cx)
    };
    let undo_key = if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    };
    let save = Action::Reader(Command::Save);

    // 1. Opening an existing sticky note for reading is NOT unsaved and writes no crash draft.
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |viewer, cx| {
            let draft = NoteDraft::editing(&saved_note).unwrap();
            viewer.edit_draft(draft, window, cx);
            let focus = viewer.focus_state(window, cx);
            assert!(viewer.editor.composing());
            assert!(
                !viewer.unsaved(cx),
                "opening saved note must not mark tab unsaved"
            );
            assert!(
                !focus.dirty,
                "status bar must not show Save changes for unchanged note"
            );
            assert!(!save.state(focus).enabled);
            assert!(!shared.read(cx).unsaved());
            assert!(!crate::workspace::session::unsaved(cx));
        });
    });
    let mut flushed = cx.update(|_, cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(flushed.try_recv().unwrap(), Some(true));
    assert!(
        cx.read(|cx| shared.read(cx).directory().is_none()),
        "reading an unchanged note must not create a crash-recovery directory"
    );

    // 2. Typing into the open note marks it unsaved and persists a crash backup.
    cx.simulate_input(" edited");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        let focus = viewer.focus_state(window, cx);
        assert_eq!(viewer.note_draft(cx).unwrap().text, "Original note edited");
        assert!(viewer.unsaved(cx));
        assert!(focus.dirty);
        assert!(save.state(focus).enabled);
        assert!(shared.read(cx).unsaved());
        assert!(crate::workspace::session::unsaved(cx));
    });
    let mut flushed = cx.update(|_, cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(flushed.try_recv().unwrap(), Some(true));
    let dir_id = cx
        .read(|cx| shared.read(cx).directory())
        .expect("half-typed note must persist a crash-recovery directory");
    assert!(
        DocumentDirectory::open(&store, &dir_id)
            .unwrap()
            .snapshot()
            .drafts
            .is_some(),
        "crash backup must store half-typed note draft"
    );

    // 3. Undoing the typing back to the original text makes it unchanged again and clears backup.
    cx.simulate_keystrokes(undo_key);
    cx.run_until_parked();
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        let focus = viewer.focus_state(window, cx);
        assert_eq!(viewer.note_draft(cx).unwrap().text, "Original note");
        assert!(
            !viewer.unsaved(cx),
            "undoing back to saved text must clear unsaved"
        );
        assert!(!focus.dirty);
        assert!(!save.state(focus).enabled);
        assert!(!shared.read(cx).unsaved());
        assert!(!crate::workspace::session::unsaved(cx));
    });
    let mut flushed = cx.update(|_, cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(flushed.try_recv().unwrap(), Some(true));
    assert!(
        DocumentDirectory::open(&store, &dir_id)
            .unwrap()
            .snapshot()
            .drafts
            .is_none(),
        "undoing back to saved text must clear the stored crash draft"
    );

    // 4. Reopened FreeText label: unchanged is clean; style or place change marks unsaved.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.cancel_note(window, cx);
            let draft = NoteDraft::editing(&saved_label).unwrap();
            viewer.edit_draft(draft, window, cx);
            assert!(!viewer.unsaved(cx));
            viewer.pick_color("#ef4444", cx);
            assert!(
                viewer.unsaved(cx),
                "colour change on open label must be unsaved"
            );
            viewer.pick_color("#111827", cx);
            assert!(
                !viewer.unsaved(cx),
                "restoring saved colour must clear unsaved"
            );
            viewer.restyle_label("fontSize", json!(20.0), cx);
            assert!(
                viewer.unsaved(cx),
                "fontSize change on open label must be unsaved"
            );
            viewer.restyle_label("fontSize", json!(14.0), cx);
            assert!(
                !viewer.unsaved(cx),
                "restoring saved fontSize must clear unsaved"
            );
            viewer.restyle_label(
                "rect",
                json!({ "left": 0.25, "top": 0.4, "width": 0.3, "height": 0.08 }),
                cx,
            );
            assert!(viewer.unsaved(cx), "moving open label must be unsaved");
            viewer.cancel_note(window, cx);
            assert!(!viewer.unsaved(cx));
        });
    });

    // 5. New sticky note is clean while empty, unsaved when typed, clean again after undo.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let draft = NoteDraft::sticky(0, PAGE, [80., 160.], "#ffd400").unwrap();
            viewer.edit_draft(draft, window, cx);
            assert!(!viewer.unsaved(cx), "empty new note must not be unsaved");
            assert!(!shared.read(cx).unsaved());
        });
    });
    cx.simulate_input("Fresh");
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(view.read(cx).unsaved(cx));
        assert!(shared.read(cx).unsaved());
    });
    cx.simulate_keystrokes(undo_key);
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!view.read(cx).unsaved(cx));
        assert!(!shared.read(cx).unsaved());
    });

    // 6. Save still commits and publishes half-typed text.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.cancel_note(window, cx);
            let draft = NoteDraft::editing(&saved_note).unwrap();
            viewer.edit_draft(draft, window, cx);
        });
    });
    cx.simulate_input(" saved");
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.run_action(save, Origin::Keyboard, window, cx);
            assert_eq!(viewer.editor.last_publish_target, Some(None));
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                edits.get("saved-note-1").unwrap().fields["contents"],
                "Original note saved"
            );
        });
    });
    cx.run_until_parked();

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn emptying_an_existing_sticky_note_counts_as_unsaved_and_saves_empty_text(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::grant::Grant;
    use crate::history::annotations::{Entity, Identity, Kind};
    use crate::store::{Store, directory::DocumentDirectory};
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::document::SharedDocument;
    use gpui::AppContext as _;
    use serde_json::json;

    let dir = crate::store::testing::scratch("empty-existing-note");
    let path = dir.join("sample.pdf");
    fs::write(&path, b"%PDF-1.4\n").unwrap();
    let grant = Grant::acquire(path.clone()).unwrap();
    let store = Store::open(&dir.join("store")).unwrap();
    let revision = crate::engine::file_revision(&path).unwrap();

    let saved_note = Entity {
        identity: Identity {
            id: "saved-note-clear".into(),
            pdf_ref: Some("pdf-note-clear".into()),
        },
        kind: Kind::Note,
        page_index: 0,
        revision: 0,
        persisted_revision: 0,
        deleted: false,
        author: Some("Reviewer".into()),
        materialized: false,
        fields: json!({
            "contents": "Delete me",
            "position": { "left": 0.1, "top": 0.15, "width": 0.04, "height": 0.04 },
            "color": "#ffd400",
            "open": false,
        })
        .as_object()
        .unwrap()
        .clone(),
        image_data: None,
    };
    let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
    edits.import(vec![saved_note.clone()], &revision).unwrap();
    install(cx, Some(dir.clone()), Some(store.clone()));
    cx.update(crate::field::install);
    let shared = cx.update(|cx| {
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        crate::workspace::session::register(&shared, cx);
        shared
    });
    let (view, cx) =
        cx.add_window_view(|window, cx| test_tab("tab-1", shared.clone(), &grant, window, cx));
    let select_all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    let undo_key = if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    };
    let save = Action::Reader(Command::Save);

    // 1. Open existing note -> clean; delete all text -> unsaved + crash backup.
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |viewer, cx| {
            let draft = NoteDraft::editing(&saved_note).unwrap();
            viewer.edit_draft(draft, window, cx);
            assert!(!viewer.unsaved(cx));
        });
    });
    cx.simulate_keystrokes(&format!("{select_all} backspace"));
    cx.run_until_parked();
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        let focus = viewer.focus_state(window, cx);
        assert_eq!(viewer.note_draft(cx).unwrap().text, "");
        assert!(
            viewer.unsaved(cx),
            "emptying an existing note must mark the tab unsaved"
        );
        assert!(focus.dirty);
        assert!(save.state(focus).enabled);
        assert!(shared.read(cx).unsaved());
        assert!(crate::workspace::session::unsaved(cx));
    });
    let mut flushed = cx.update(|_, cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(flushed.try_recv().unwrap(), Some(true));
    let dir_id = cx
        .read(|cx| shared.read(cx).directory())
        .expect("cleared existing note must write a crash draft");
    assert!(
        DocumentDirectory::open(&store, &dir_id)
            .unwrap()
            .snapshot()
            .drafts
            .is_some()
    );

    // 2. Undoing back to original text clears unsaved and removes the crash draft.
    cx.simulate_keystrokes(undo_key);
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.note_draft(cx).unwrap().text, "Delete me");
        assert!(!viewer.unsaved(cx));
        assert!(!shared.read(cx).unsaved());
    });
    let mut flushed = cx.update(|_, cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(flushed.try_recv().unwrap(), Some(true));
    assert!(
        DocumentDirectory::open(&store, &dir_id)
            .unwrap()
            .snapshot()
            .drafts
            .is_none()
    );

    // 3. Clearing again and committing saves empty contents (""), undo restores "Delete me".
    cx.simulate_keystrokes(&format!("{select_all} backspace"));
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.commit_note(window, cx);
            assert!(!viewer.editor.composing());
            assert_eq!(viewer.editor.notice, None);
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                edits.get("saved-note-clear").unwrap().fields["contents"],
                ""
            );
            assert!(viewer.unsaved(cx));
            viewer.history(false, cx);
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                edits.get("saved-note-clear").unwrap().fields["contents"],
                "Delete me"
            );
            assert!(!viewer.unsaved(cx));
        });
    });

    // 4. Submitting a brand-new empty sticky note still refuses with writeNote.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let fresh = NoteDraft::sticky(0, PAGE, [80., 180.], "#ffd400").unwrap();
            viewer.edit_draft(fresh, window, cx);
            viewer.commit_note(window, cx);
            assert!(viewer.editor.composing());
            assert_eq!(
                viewer.editor.notice.as_ref().map(|n| n.key()),
                Some("noteWindow.writeNote")
            );
            viewer.cancel_note(window, cx);
        });
    });

    // 5. Clearing and running Save commits empty contents and publishes. Last: the fixture is not a
    // readable PDF, so how the Save ends depends on whether an engine sits beside the test binary
    // (with one, the viewer stays busy on a Save As prompt).
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let draft = NoteDraft::editing(&saved_note).unwrap();
            viewer.edit_draft(draft, window, cx);
        });
    });
    cx.simulate_keystrokes(&format!("{select_all} backspace"));
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.run_action(save, Origin::Keyboard, window, cx);
            assert_eq!(viewer.editor.last_publish_target, Some(None));
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                edits.get("saved-note-clear").unwrap().fields["contents"],
                ""
            );
        });
    });
    cx.run_until_parked();

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn save_keeps_open_note_open_preserves_caret_marks_later_typing_unsaved_and_uses_one_undo_step(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::EntityInputHandler as _;

    let (dir, view, cx) = editable_tab("save-keeps-note-open", cx);
    let save = Action::Reader(Command::Save);

    // 1. Open a brand-new sticky note, type "Hello", select "el" (1..3), then Save.
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |viewer, cx| {
            let fresh = NoteDraft::sticky(0, PAGE, [120., 620.], "#ffd400");
            viewer.open_draft(fresh, window, cx);
        });
    });
    cx.simulate_input("Hello");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let field = view.read(cx).editor.draft.as_ref().unwrap().field.clone();
        field.update(cx, |f, cx| {
            f.replace_text_in_range(Some(1..3), "el", window, cx);
            f.select_range_for_test(1, 3, window, cx);
        });
        view.update(cx, |viewer, cx| {
            viewer.run_action(save, Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();

    // Window stays open, focus/caret/selection stay, text is in history, draft is clean.
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.editor.composing(),
            "Save must not close an open note"
        );
        assert!(
            viewer.editor.draft_focus(cx).unwrap().is_focused(window),
            "Save must keep keyboard focus in the open note field"
        );
        let field = viewer.editor.draft.as_ref().unwrap().field.read(cx);
        assert_eq!(field.text(), "Hello");
        assert_eq!(
            field.caret(),
            (1, 3),
            "Save must preserve caret and selection"
        );
        assert!(
            viewer.unsaved_note_draft(cx).is_none(),
            "saved text must no longer count as unsaved draft"
        );
        let edits = viewer.edit_snapshot().unwrap().1;
        assert_eq!(edits.live().count(), 1);
        assert_eq!(edits.live().next().unwrap().fields["contents"], "Hello");
    });

    // 2. Typing more marks the note unsaved again; second Save keeps it open too.
    cx.update(|window, cx| {
        let field = view.read(cx).editor.draft.as_ref().unwrap().field.clone();
        field.update(cx, |f, cx| f.select_range_for_test(5, 5, window, cx));
    });
    cx.simulate_input(" world");
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.has_unsaved_note(cx),
            "typing after Save must count as unsaved again"
        );
        assert!(viewer.unsaved(cx));
    });
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.run_action(save, Origin::Toolbar, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        assert!(viewer.editor.composing());
        assert!(viewer.editor.draft_focus(cx).unwrap().is_focused(window));
        assert_eq!(
            viewer
                .edit_snapshot()
                .unwrap()
                .1
                .live()
                .next()
                .unwrap()
                .fields["contents"],
            "Hello world"
        );
    });

    // Typing goes on where the Save left it, and one Undo returns to what was saved.
    cx.simulate_input(" there");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            view.read(cx).note_draft(cx).unwrap().text,
            "Hello world",
            "one Undo after Save returns to the saved text"
        );
    });

    // 3. Type "!", close the note, then press document Undo ONCE -> entire writing session undone!
    cx.simulate_input("!");
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.escape_note(window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            assert!(!viewer.editor.composing());
            assert_eq!(
                viewer
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .live()
                    .next()
                    .unwrap()
                    .fields["contents"],
                "Hello world!"
            );
            viewer.history(false, cx);
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                edits.live().count(),
                0,
                "one Undo must undo the whole writing session across repeated Saves"
            );
            assert!(!edits.can_undo());
        });
    });

    let _ = fs::remove_dir_all(dir);
}

fn saved_sticky_entity(
    id: &str,
    page_index: u32,
    contents: &str,
) -> crate::history::annotations::Entity {
    crate::history::annotations::Entity {
        kind: crate::history::annotations::Kind::Note,
        identity: crate::history::annotations::Identity {
            id: id.into(),
            pdf_ref: Some("10 0 R".into()),
        },
        page_index,
        revision: 0,
        persisted_revision: 0,
        deleted: false,
        author: None,
        materialized: false,
        image_data: None,
        fields: serde_json::json!({
            "contents": contents,
            "position": {"left": 0.2, "top": 0.3, "width": 0.04, "height": 0.04},
            "color": "#ffd400",
            "open": false,
            "createdAt": 1,
            "modifiedAt": 1,
        })
        .as_object()
        .unwrap()
        .clone(),
    }
}

fn saved_label_entity(
    id: &str,
    page_index: u32,
    text: &str,
) -> crate::history::annotations::Entity {
    crate::history::annotations::Entity {
        kind: crate::history::annotations::Kind::TextBox,
        identity: crate::history::annotations::Identity {
            id: id.into(),
            pdf_ref: Some("12 0 R".into()),
        },
        page_index,
        revision: 0,
        persisted_revision: 0,
        deleted: false,
        author: None,
        materialized: false,
        image_data: None,
        fields: serde_json::json!({
            "text": text,
            "rect": {"left": 0.15, "top": 0.25, "width": 0.35, "height": 0.12},
            "rotation": 0,
            "fontSize": 14.0,
            "color": "#111827",
            "createdAt": 1,
            "modifiedAt": 1,
        })
        .as_object()
        .unwrap()
        .clone(),
    }
}

#[gpui::test]
fn note_follow_linked_undo_and_save_does_not_rewrite_old_edit(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "note-follow-linked-undo");
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (
            views.a.clone(),
            views.b.clone(),
            views.shared.clone(),
            views.dir.clone(),
        )
    });
    let note_id = "saved-note-linked-undo";
    let seed = saved_sticky_entity(note_id, 0, "Old");
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            doc.edits
                .as_mut()
                .unwrap()
                .import(vec![seed.clone()], &revision)
                .unwrap();
            doc.edits.as_mut().unwrap().set_fake_publish_for_test();
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Pane A: edit "Old" -> "New", Save; card stays open and clean.
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get(note_id)
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            let field = viewer.editor.draft.as_ref().unwrap().field.clone();
            field.update(cx, |f, cx| f.set_text("New", window, cx));
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(a.read(cx).editor.composing());
        assert_eq!(a.read(cx).note_draft(cx).unwrap().text, "New");
        assert!(!a.read(cx).has_unsaved_note(cx));
        assert_eq!(
            b.read(cx)
                .edit_snapshot()
                .unwrap()
                .1
                .get(note_id)
                .unwrap()
                .fields["contents"],
            "New"
        );
    });

    // Linked pane B: Undo -> reverts entity to "Old".
    cx.update(|_, cx| {
        b.update(cx, |viewer, cx| viewer.history(false, cx));
    });
    cx.run_until_parked();

    // Pane A's unchanged open card must follow "Old" and must NOT count as unsaved.
    cx.read(|cx| {
        let viewer = a.read(cx);
        assert!(viewer.editor.composing(), "card stays open following Old");
        assert_eq!(
            viewer.note_draft(cx).unwrap().text,
            "Old",
            "unchanged card must follow linked Undo"
        );
        assert!(
            !viewer.has_unsaved_note(cx),
            "unchanged card after linked Undo must not look unsaved"
        );
    });

    // Back in A: Save without typing must NOT write "New" back.
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            a.read(cx)
                .edit_snapshot()
                .unwrap()
                .1
                .get(note_id)
                .unwrap()
                .fields["contents"],
            "Old",
            "Save without typing must not rewrite undone New text"
        );
    });

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn note_follow_one_pane_undo_from_menu_and_save_does_not_rewrite(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("note-follow-one-pane-undo", cx);
    let note_id = "saved-note-one-pane";
    let seed = saved_sticky_entity(note_id, 0, "Old");
    cx.update(|window, cx| {
        window.activate_window();
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            doc.edits
                .as_mut()
                .unwrap()
                .import(vec![seed.clone()], &revision)
                .unwrap();
            doc.edits.as_mut().unwrap().set_fake_publish_for_test();
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Edit "Old" -> "New", Save -> card stays open.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get(note_id)
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            let field = viewer.editor.draft.as_ref().unwrap().field.clone();
            field.update(cx, |f, cx| f.set_text("New", window, cx));
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();

    // Move focus to the page and run Undo from the menu.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            window.focus(&viewer.focus, cx);
            let focus = viewer.focus_state(window, cx);
            assert!(
                Action::Reader(Command::Undo).state(focus).enabled,
                "Undo must be enabled from the menu when focus is on the page"
            );
            viewer.run_action(Action::Reader(Command::Undo), Origin::Menu, window, cx);
        });
    });
    cx.run_until_parked();

    // Card must follow "Old" and Save without typing must keep "Old".
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            assert!(viewer.editor.composing());
            assert_eq!(viewer.note_draft(cx).unwrap().text, "Old");
            assert!(!viewer.has_unsaved_note(cx));
            viewer.run_action(Action::Reader(Command::Save), Origin::Menu, window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            view.read(cx)
                .edit_snapshot()
                .unwrap()
                .1
                .get(note_id)
                .unwrap()
                .fields["contents"],
            "Old"
        );
    });

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn note_follow_page_moved_updates_page_and_keeps_cursor_and_card_size(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "note-follow-page-moved");
    let (a, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.shared.clone(), views.dir.clone())
    });
    let note_id = "saved-note-last-page";
    let seed = saved_sticky_entity(note_id, 3, "Pinned note");
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            doc.edits
                .as_mut()
                .unwrap()
                .import(vec![seed.clone()], &revision)
                .unwrap();
            cx.notify();
        });
    });
    cx.run_until_parked();

    let custom_size = gpui::size(gpui::px(420.0), gpui::px(310.0));
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get(note_id)
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            let draft = viewer.editor.draft.as_mut().unwrap();
            draft.window.size = Some(custom_size);
            let field = draft.field.clone();
            field.update(cx, |f, cx| f.select_range_for_test(2, 5, window, cx));
            assert_eq!(draft.note.page(), 4);
        });
    });
    cx.run_until_parked();

    // Linked pane B moves page 4 (index 3) to page 1 (index 0).
    let moved_entity = saved_sticky_entity(note_id, 0, "Pinned note");
    let map = crate::history::pages::PageMap::move_pages(4, &[3], 0).unwrap();
    cx.update(|_, cx| {
        shared.update(cx, |doc, cx| {
            doc.commit_pages_for_test(map, vec![moved_entity], cx);
        });
    });
    cx.run_until_parked();

    cx.read(|cx| {
        let viewer = a.read(cx);
        let draft = viewer
            .editor
            .draft
            .as_ref()
            .expect("card must stay open after page move");
        assert_eq!(
            draft.note.page(),
            1,
            "card must follow moved page to page 1"
        );
        assert_eq!(draft.field.read(cx).text(), "Pinned note");
        assert_eq!(
            draft.field.read(cx).caret(),
            (2, 5),
            "cursor/selection must stay when text is unchanged"
        );
        assert_eq!(
            draft.window.size,
            Some(custom_size),
            "card size must stay when text is unchanged"
        );
        assert!(!viewer.has_unsaved_note(cx));
    });

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn note_follow_page_deleted_closes_clean_card_and_blocks_when_unsaved(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "note-follow-page-deleted");
    let (a, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.shared.clone(), views.dir.clone())
    });
    let note_id = "saved-note-delete-page";
    let seed = saved_sticky_entity(note_id, 3, "On last page");
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            doc.edits
                .as_mut()
                .unwrap()
                .import(vec![seed.clone()], &revision)
                .unwrap();
            doc.edits.as_mut().unwrap().set_fake_publish_for_test();
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Part 1: unsaved typing in A blocks page deletion in B via run_pages.
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get(note_id)
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            let field = viewer.editor.draft.as_ref().unwrap().field.clone();
            field.update(cx, |f, cx| f.set_text("Unsaved typing", window, cx));
            viewer.sync_note(cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let generation = shared.read(cx).generation;
        let err = shared
            .update(cx, |doc, cx| {
                doc.run_pages(
                    crate::pilot_edit::PageOp::Delete { pages: vec![3] },
                    vec![PAGE; 4].into(),
                    generation,
                    cx,
                )
            })
            .expect_err("run_pages must refuse while any view has an unsaved note");
        assert_eq!(err.code, "note");
    });

    // Save in A so the card stays open and clean, then delete page 4 from B.
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| a.read(cx).editor.composing() && !a.read(cx).has_unsaved_note(cx)));

    // Replace inert PDF with 3 pages and commit page-4 deletion.
    let path = dir.join("pages.pdf");
    cx.update(|_, cx| {
        cx.global::<crate::workspace::session::Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![PAGE; 3]);
    });
    let map = crate::history::pages::PageMap::delete(4, &[3]).unwrap();
    cx.update(|_, cx| {
        shared.update(cx, |doc, cx| {
            doc.commit_pages_for_test(map, vec![], cx);
        });
    });
    cx.run_until_parked();

    // Card must close silently, nothing is unsaved, and Save must not fail with page-unavailable.
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            assert!(
                !viewer.editor.composing(),
                "deleted page must close clean open card silently"
            );
            assert!(!viewer.has_unsaved_note(cx));
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
            assert!(
                viewer.editor.feedback_state().map(|notice| notice.key())
                    != Some("errors.annotation.notePageUnavailable"),
                "Save must not refuse with missing page error"
            );
        });
    });

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn note_follow_typed_text_survives_linked_undo_and_does_not_coalesce_undone_step(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "note-follow-typed-survives-undo");
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (
            views.a.clone(),
            views.b.clone(),
            views.shared.clone(),
            views.dir.clone(),
        )
    });
    let note_id = "saved-note-typed-survives";
    let seed = saved_sticky_entity(note_id, 0, "Old");
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            doc.edits
                .as_mut()
                .unwrap()
                .import(vec![seed.clone()], &revision)
                .unwrap();
            doc.edits.as_mut().unwrap().set_fake_publish_for_test();
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Pane A: edit "Old" -> "New", Save, then type " plus" without saving.
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get(note_id)
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            let field = viewer.editor.draft.as_ref().unwrap().field.clone();
            field.update(cx, |f, cx| f.set_text("New", window, cx));
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let field = viewer.editor.draft.as_ref().unwrap().field.clone();
            field.update(cx, |f, cx| f.set_text("New plus", window, cx));
            viewer.sync_note(cx);
        });
    });
    cx.run_until_parked();

    // Linked pane B: Undo -> reverts document to "Old".
    cx.update(|_, cx| {
        b.update(cx, |viewer, cx| viewer.history(false, cx));
    });
    cx.run_until_parked();

    // Pane A must keep "New plus" unsaved, and clear session_undo_key.
    cx.read(|cx| {
        let viewer = a.read(cx);
        let draft = viewer.editor.draft.as_ref().expect("card must stay open");
        assert_eq!(draft.field.read(cx).text(), "New plus");
        assert!(viewer.has_unsaved_note(cx));
        assert!(shared.read(cx).has_open_note());
        assert_eq!(
            draft.session_undo_key, None,
            "session_undo_key must be cleared when its undo step was undone"
        );
    });

    // Even if Pane B redoes the old step, A's next Save must NOT coalesce into the undone step.
    cx.update(|_, cx| {
        b.update(cx, |viewer, cx| viewer.history(true, cx));
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        b.update(cx, |viewer, cx| {
            assert_eq!(
                viewer
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get(note_id)
                    .unwrap()
                    .fields["contents"],
                "New plus"
            );
            // One Undo reverts to "New" (proving it was a distinct step, not coalesced into Old->New).
            viewer.history(false, cx);
            assert_eq!(
                viewer
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get(note_id)
                    .unwrap()
                    .fields["contents"],
                "New",
                "new edit after undo must not coalesce into the previously undone step"
            );
        });
    });

    let _ = fs::remove_dir_all(dir);
}

/// The label goes in the other view while this one still shapes its text: the tab must not stay busy.
#[gpui::test]
fn a_label_removed_elsewhere_during_its_commit_leaves_the_tab_usable(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "label-removed-during-commit");
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (
            views.a.clone(),
            views.b.clone(),
            views.shared.clone(),
            views.dir.clone(),
        )
    });
    let id = "removed-during-commit";
    let seed = saved_label_entity(id, 3, "Label");
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            let edits = doc.edits.as_mut().unwrap();
            edits.import(vec![seed.clone()], &revision).unwrap();
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let draft = NoteDraft::editing(&seed).unwrap();
            viewer.edit_draft(draft, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            viewer.commit_note(window, cx);
            assert!(viewer.editor.busy(), "the worker shapes the text");
        });
        b.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.remove(id).unwrap();
            viewer.commit_edits(edits, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = a.read(cx);
        assert!(!viewer.editor.composing(), "the label is gone");
        assert!(!viewer.editor.busy(), "nothing is under way any more");
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn note_follow_open_freetext_label_follows_undo_page_move_and_delete(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "note-follow-freetext-label");
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (
            views.a.clone(),
            views.b.clone(),
            views.shared.clone(),
            views.dir.clone(),
        )
    });
    let label_id = "saved-label-follow";
    let seed = saved_label_entity(label_id, 3, "Old label");
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            doc.edits
                .as_mut()
                .unwrap()
                .import(vec![seed.clone()], &revision)
                .unwrap();
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Update label in B from "Old label" to "New label", then open it clean in A.
    cx.update(|_, cx| {
        b.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .update(
                    label_id,
                    serde_json::Map::from_iter([("text".into(), serde_json::json!("New label"))]),
                )
                .unwrap();
            viewer.commit_edits(edits, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get(label_id)
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            assert_eq!(viewer.note_draft(cx).unwrap().text, "New label");
        });
    });
    cx.run_until_parked();

    // 1. Linked Undo in B reverts label to "Old label" -> A's open label follows.
    cx.update(|_, cx| b.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = a.read(cx);
        assert!(viewer.editor.composing());
        assert_eq!(viewer.note_draft(cx).unwrap().text, "Old label");
        assert!(!viewer.has_unsaved_note(cx));
    });

    // 2. Move page 4 -> page 1 -> A's open label follows to page 1 and preserves caret.
    cx.update(|window, cx| {
        let field = a.read(cx).editor.draft.as_ref().unwrap().field.clone();
        field.update(cx, |f, cx| f.select_range_for_test(1, 4, window, cx));
    });
    let moved_label = saved_label_entity(label_id, 0, "Old label");
    let move_map = crate::history::pages::PageMap::move_pages(4, &[3], 0).unwrap();
    cx.update(|_, cx| {
        shared.update(cx, |doc, cx| {
            doc.commit_pages_for_test(move_map, vec![moved_label], cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = a.read(cx);
        let draft = viewer.editor.draft.as_ref().expect("label stays open");
        assert_eq!(draft.note.page(), 1);
        assert_eq!(draft.field.read(cx).caret(), (1, 4));
        assert!(!viewer.has_unsaved_note(cx));
    });

    // 3. Delete page 1 -> A's open label closes silently and nothing is unsaved.
    let path = dir.join("pages.pdf");
    cx.update(|_, cx| {
        cx.global::<crate::workspace::session::Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![PAGE; 3]);
    });
    let delete_map = crate::history::pages::PageMap::delete(4, &[0]).unwrap();
    cx.update(|_, cx| {
        shared.update(cx, |doc, cx| {
            doc.commit_pages_for_test(delete_map, vec![], cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = a.read(cx);
        assert!(!viewer.editor.composing(), "deleted page closes open label");
        assert!(!viewer.has_unsaved_note(cx));
    });

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn an_open_note_takes_no_text_while_its_pages_are_moving(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "note-locked-while-paging");
    let (a, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.shared.clone(), views.dir.clone())
    });
    let note_id = "saved-note-paging";
    let seed = saved_sticky_entity(note_id, 1, "Old");
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            let edits = doc.edits.as_mut().unwrap();
            edits.import(vec![seed.clone()], &revision).unwrap();
            cx.notify();
        });
        a.update(cx, |viewer, cx| {
            viewer.edit_draft(NoteDraft::editing(&seed).unwrap(), window, cx);
        });
    });
    cx.run_until_parked();
    // This window paints nothing, so the lock is read from the field the keys would reach.
    let locked = |cx: &mut gpui::VisualTestContext| {
        cx.read(|cx| {
            let draft = a.read(cx).editor.draft.as_ref().unwrap();
            draft.field.read(cx).is_read_only()
        })
    };
    assert!(!locked(cx));

    // An operation that changed nothing gives the card back.
    for paging in [true, false] {
        cx.update(|_, cx| {
            shared.update(cx, |doc, cx| {
                doc.paging = paging;
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert_eq!(locked(cx), paging);
    }

    // Page 2 is gone, and this view has not read the new file yet.
    let path = dir.join("pages.pdf");
    let gate = cx.update(|_, cx| {
        let readers = &cx.global::<crate::workspace::session::Session>().readers;
        readers.inert_pdf_pages(path, vec![PAGE; 3]);
        readers.push_open_gate()
    });
    cx.update(|_, cx| {
        shared.update(cx, |doc, cx| {
            let map = crate::history::pages::PageMap::delete(4, &[1]).unwrap();
            doc.commit_pages_for_test(map, vec![], cx);
        });
    });
    cx.run_until_parked();
    assert!(locked(cx), "the view does not know yet where the page went");
    drop(gate);
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = a.read(cx);
        assert!(!viewer.editor.composing(), "the note left with its page");
        assert!(!shared.read(cx).has_open_note());
    });

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn text_typed_into_a_saved_note_survives_undo_of_its_creation(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "note-undone-creation");
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (
            views.a.clone(),
            views.b.clone(),
            views.shared.clone(),
            views.dir.clone(),
        )
    });
    let write = |text: &'static str, cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                let field = viewer.editor.draft.as_ref().unwrap().field.clone();
                field.update(cx, |field, cx| field.set_text(text, window, cx));
                viewer.sync_note(cx);
            });
        });
        cx.run_until_parked();
    };
    let save = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
            });
        });
        cx.run_until_parked();
    };
    let id = cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, _| {
            doc.edits.as_mut().unwrap().set_fake_publish_for_test();
        });
        let note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        let id = note.id().to_owned();
        a.update(cx, |viewer, cx| viewer.edit_draft(note, window, cx));
        id
    });
    write("First", cx);
    save(cx);
    write("First and second", cx);
    cx.update(|_, cx| b.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        let edits = shared.read(cx).edits.as_ref().unwrap();
        assert!(edits.get(&id).is_none(), "Undo removed the note");
    });

    save(cx);
    cx.read(|cx| {
        assert!(a.read(cx).editor.feedback_state().is_none());
        let edits = shared.read(cx).edits.as_ref().unwrap();
        assert_eq!(
            edits.get(&id).unwrap().fields["contents"],
            "First and second"
        );
        assert!(!a.read(cx).has_unsaved_note(cx));
    });
    // Undo takes the note away again, Redo brings it back.
    for (redo, there) in [(false, false), (true, true)] {
        cx.update(|_, cx| b.update(cx, |viewer, cx| viewer.history(redo, cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = shared.read(cx).edits.as_ref().unwrap();
            assert_eq!(edits.get(&id).is_some(), there);
        });
    }

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn an_emptied_label_keeps_its_new_style_when_the_document_changes(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "label-emptied-style");
    let (a, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.shared.clone(), views.dir.clone())
    });
    let seed = saved_label_entity("saved-label-emptied", 0, "Old label");
    cx.update(|window, cx| {
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            let edits = doc.edits.as_mut().unwrap();
            edits.import(vec![seed.clone()], &revision).unwrap();
            cx.notify();
        });
        a.update(cx, |viewer, cx| {
            viewer.edit_draft(NoteDraft::editing(&seed).unwrap(), window, cx);
            viewer.restyle_label("fontSize", serde_json::json!(20.0), cx);
            let field = viewer.editor.draft.as_ref().unwrap().field.clone();
            field.update(cx, |field, cx| field.set_text("", window, cx));
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| shared.update(cx, |_, cx| cx.notify()));
    cx.run_until_parked();
    cx.read(|cx| {
        let note = a.read(cx).note_draft(cx).unwrap();
        assert_eq!(note.text, "");
        assert_eq!(note.label_field("fontSize"), Some(&serde_json::json!(20.0)));
    });

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn export_failure_toast_with_retry_survives_tab_snapshot_transfer(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    // The transferred view opens the file with a real reader, which answers from its own thread.
    cx.executor().allow_parking();
    let (dir, view, cx) = editable_tab("export-toast-transfer", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.set_export_failure_for_test("Export failed", Action::ExportImages, cx);
        });
    });
    cx.run_until_parked();

    let (seed, tab_id) = cx.read(|cx| {
        let viewer = view.read(cx);
        (
            viewer.snapshot(cx).expect("snapshot"),
            viewer.tab.id.clone(),
        )
    });
    let transferred = cx.update(|window, cx| {
        cx.new(|cx| {
            crate::viewport::Viewer::tab(
                crate::viewport::tab::tests::test_options(),
                seed,
                window,
                cx,
            )
        })
    });
    cx.run_until_parked();

    cx.read(|cx| {
        let toast = transferred
            .read(cx)
            .export_toast(&tab_id, &transferred, cx)
            .expect("export failure toast must survive tab transfer");
        assert!(
            toast
                .actions
                .iter()
                .any(|a| a.id.as_ref() == "export-retry"),
            "Retry action must survive tab transfer"
        );
    });

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_save_from_the_other_pane_writes_the_note_left_open_here(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "note-left-for-other-pane");
    let (a, b, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.b.clone(), views.dir.clone())
    });
    cx.update(|window, cx| {
        window.activate_window();
        let shared = a.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, cx| {
            doc.edits.as_mut().unwrap().set_fake_publish_for_test();
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            let mut note = sticky("Typed on the right");
            note.text.push('!');
            viewer.edit_draft(note, window, cx);
            assert!(viewer.has_unsaved_note(cx));
            // What the workspace does first when another pane is pressed.
            viewer.share_open_note(window, cx);
            assert!(viewer.editor.composing(), "the card stays open");
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            assert!(viewer.unsaved(cx), "both views show the change");
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!a.read(cx).unsaved(cx) && !b.read(cx).unsaved(cx));
        let edits = a.read(cx).edit_snapshot().unwrap().1;
        let note = edits.live().next().expect("the note was saved");
        assert_eq!(note.fields["contents"], "Typed on the right!");
        assert_eq!(
            b.read(cx).note_draft(cx).unwrap().text,
            "Typed on the right!"
        );
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn a_note_refused_while_its_pane_is_left_does_not_take_the_focus_back(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "note-refused-while-left");
    let (a, b, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.b.clone(), views.dir.clone())
    });
    let mut seed = saved_sticky_entity("locked-note", 0, "Old");
    seed.fields
        .insert("readOnly".into(), serde_json::json!(true));
    cx.update(|window, cx| {
        window.activate_window();
        let shared = a.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            let edits = doc.edits.as_mut().unwrap();
            edits.import(vec![seed.clone()], &revision).unwrap();
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            // The open note does not know of the lock, or it could not be typed in.
            let mut open = seed.clone();
            open.fields.remove("readOnly");
            viewer.edit_draft(NoteDraft::editing(&open).unwrap(), window, cx);
            let field = viewer.editor.draft.as_ref().unwrap().field.clone();
            field.update(cx, |f, cx| f.set_text("New", window, cx));
        });
        let page = a.read(cx).focus.clone();
        window.focus(&page, cx);
        b.update(cx, |viewer, cx| viewer.share_open_note(window, cx));
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(a.read(cx).focus.is_focused(window));
        let viewer = b.read(cx);
        assert!(viewer.editor.notice.is_some(), "the refusal is said");
        assert_eq!(viewer.note_draft(cx).unwrap().text, "New");
        assert!(viewer.has_unsaved_note(cx));
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn text_typed_into_an_annotation_deleted_in_the_other_pane_is_never_lost(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "deleted-host-draft");
    let (a, b, shared, dir) = cx.read(|cx| {
        let v = views.read(cx);
        (v.a.clone(), v.b.clone(), v.shared.clone(), v.dir.clone())
    });
    let note = saved_sticky_entity("deleted-note", 0, "Old");
    let label = saved_label_entity("deleted-label", 0, "Old");
    let mut markup = saved_sticky_entity("deleted-highlight", 0, "Old");
    markup.kind = crate::history::annotations::Kind::TextMarkup;
    markup.identity.pdf_ref = Some("14 0 R".into());
    markup.fields = serde_json::json!({"subtype":"Highlight","contents":"Old","quadPoints":[{"left":0.1,"top":0.1,"width":0.3,"height":0.03}],"color":"#ffd400","opacity":0.5,"createdAt":1,"modifiedAt":1}).as_object().unwrap().clone();
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            doc.edits
                .as_mut()
                .unwrap()
                .import(vec![note, label, markup], &revision)
                .unwrap();
            cx.notify();
        });
    });
    cx.run_until_parked();
    for (id, key) in [
        ("deleted-note", "contents"),
        ("deleted-highlight", "contents"),
        ("deleted-label", "text"),
    ] {
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                let entity = viewer.edit_snapshot().unwrap().1.get(id).unwrap().clone();
                viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
                let field = viewer.editor.draft.as_ref().unwrap().field.clone();
                field.update(cx, |f, cx| f.set_text("Typed in pane A", window, cx));
            })
        });
        cx.update(|_, cx| {
            b.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.remove(id).unwrap();
                viewer.commit_edits(edits, cx);
            })
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let v = a.read(cx);
            assert!(v.edit_snapshot().unwrap().1.get(id).is_none());
            assert_eq!(v.note_draft(cx).unwrap().text, "Typed in pane A");
            assert!(v.has_unsaved_note(cx));
            assert!(shared.read(cx).note_owner(id).is_some());
        });
        // A comment cannot come back without its highlight: the editor keeps the text.
        if id == "deleted-highlight" {
            cx.update(|window, cx| a.update(cx, |viewer, cx| viewer.commit_note(window, cx)));
            cx.run_until_parked();
            cx.read(|cx| {
                assert!(a.read(cx).edit_snapshot().unwrap().1.get(id).is_none());
                assert_eq!(a.read(cx).note_draft(cx).unwrap().text, "Typed in pane A");
                assert!(a.read(cx).editor.feedback_state().is_some());
            });
        }
        cx.update(|_, cx| b.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                a.read(cx)
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get(id)
                    .unwrap()
                    .fields[key],
                "Old"
            );
            assert_eq!(a.read(cx).note_draft(cx).unwrap().text, "Typed in pane A");
        });
        // The FreeText worker race is tested separately with a prepared appearance,
        // without requiring the real engine for this ordinary GPUI test.
        if id == "deleted-label" {
            continue;
        }
        cx.update(|window, cx| a.update(cx, |viewer, cx| viewer.commit_note(window, cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                b.read(cx)
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get(id)
                    .unwrap()
                    .fields[key],
                "Typed in pane A"
            );
            assert!(!a.read(cx).has_unsaved_note(cx));
        });
    }
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn raw_engine_save_failure_uses_localized_title_and_retains_details(cx: &mut gpui::TestAppContext) {
    use crate::shell::{
        catalog::{Strings, language},
        settings::Settings,
    };
    let (dir, view, cx) = editable_tab("localized-save-failure", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            cx.global_mut::<Settings>().active.strings = Strings::new(language("de"));
            let detail = "ENGINE_SENTINEL_UNTRANSLATED";
            let key = "errors.save.nativeFailure";
            leave_open_edit(viewer, cx);
            viewer.save_refused(crate::engine::Error::new("native-failure", detail), cx);
            let toast = viewer
                .collect_toasts("t", &cx.entity(), cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-editor-t")
                .unwrap();
            let s = &cx.global::<Settings>().active.strings;
            assert_eq!(toast.title.as_ref(), s.text(key));
            assert_ne!(toast.title.as_ref(), key);
            assert_ne!(toast.title.as_ref(), Strings::new(language("en")).text(key));
            assert!(toast.details.as_ref().is_some_and(|d| d.contains(detail)));
            assert!(!toast.title.contains(detail));
        })
    });
    fs::remove_dir_all(dir).unwrap();
}
#[gpui::test]
fn an_unrecognized_picture_uses_localized_format_help(cx: &mut gpui::TestAppContext) {
    use crate::shell::{
        catalog::{Strings, language},
        settings::Settings,
    };
    let (dir, view, cx) = editable_tab("localized-image-format", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            cx.global_mut::<Settings>().active.strings = Strings::new(language("de"));
            let key = "errors.annotation.imageFormat";
            viewer.place_image(vec![0, 1, 2], cx);
            let toast = viewer
                .collect_toasts("t", &cx.entity(), cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-editor-t")
                .unwrap();
            let s = &cx.global::<Settings>().active.strings;
            assert_eq!(toast.title.as_ref(), s.text(key));
            assert_ne!(toast.title.as_ref(), key);
            assert_ne!(toast.title.as_ref(), Strings::new(language("en")).text(key));
            assert!(
                toast
                    .details
                    .as_ref()
                    .is_some_and(|d| d.contains("PNG, JPEG"))
            );
            assert!(!viewer.editor.picture_pending());
        })
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn opening_same_clean_note_in_second_pane_closes_first_pane_and_prevents_dual_drafts(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "clean-note-two-panes");
    let (a, b, shared, dir) = cx.read(|cx| {
        let v = views.read(cx);
        (v.a.clone(), v.b.clone(), v.shared.clone(), v.dir.clone())
    });
    let note = saved_sticky_entity("n-clean", 0, "Initial");
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            doc.edits
                .as_mut()
                .unwrap()
                .import(vec![note], &revision)
                .unwrap();
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Pane A opens the note cleanly: not marked unsaved, yet owned by Pane A.
    let (tab_a, tab_b) = cx.update(|window, cx| {
        let tab_a = a.read(cx).tab.id.clone();
        let tab_b = b.read(cx).tab.id.clone();
        a.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-clean")
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
        });
        (tab_a, tab_b)
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(a.read(cx).editor.composing());
        assert!(!a.read(cx).has_unsaved_note(cx));
        assert!(!shared.read(cx).unsaved());
        assert_eq!(shared.read(cx).note_owner("n-clean"), Some(tab_a.as_str()));
    });

    // Pane B opens the same note cleanly -> Pane A must close its copy at once.
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-clean")
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(
            !a.read(cx).editor.composing(),
            "opening a clean note in Pane B must close Pane A's copy"
        );
        assert!(b.read(cx).editor.composing());
        assert_eq!(b.read(cx).note_draft(cx).unwrap().text, "Initial");
        assert_eq!(shared.read(cx).note_owner("n-clean"), Some(tab_b.as_str()));
    });

    // After sharing keeps Pane B's note open cleanly, opening it in Pane A closes Pane B too.
    cx.update(|window, cx| {
        let field = b.read(cx).editor.draft.as_ref().unwrap().field.clone();
        field.update(cx, |f, cx| f.set_text("Saved in B", window, cx));
        b.update(cx, |viewer, cx| {
            viewer.share_open_note(window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(b.read(cx).editor.composing());
        assert!(!b.read(cx).has_unsaved_note(cx));
        assert_eq!(shared.read(cx).note_owner("n-clean"), Some(tab_b.as_str()));
    });
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-clean")
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(
            !b.read(cx).editor.composing(),
            "Pane B's shared note must close when Pane A opens it"
        );
        assert!(a.read(cx).editor.composing());
        assert_eq!(a.read(cx).note_draft(cx).unwrap().text, "Saved in B");
        assert_eq!(shared.read(cx).note_owner("n-clean"), Some(tab_a.as_str()));
    });

    // Closing Pane A releases ownership cleanly.
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| viewer.escape_note(window, cx));
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!a.read(cx).editor.composing());
        assert_eq!(shared.read(cx).note_owner("n-clean"), None);
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn undo_with_empty_field_history_keeps_existing_open_note_open(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("undo-empty-note-stays-open", cx);
    let note = saved_sticky_entity("n-undo", 0, "Original");
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |viewer, cx| {
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |doc, cx| {
                let revision = doc.destination().to_string_lossy().into_owned();
                doc.edits
                    .as_mut()
                    .unwrap()
                    .import(vec![note], &revision)
                    .unwrap();
                cx.notify();
            });
        });
    });
    cx.run_until_parked();

    // Case 1: Existing note emptied to "" with empty local field undo stack (e.g. after tab move).
    // Undo must restore "Original" and keep the note open and focused.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let saved = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-undo")
                .unwrap()
                .clone();
            let mut draft = NoteDraft::editing(&saved).unwrap();
            draft.text.clear();
            viewer.restore_note_for_test(draft, cx);
            let focus = viewer.editor.draft_focus(cx).unwrap();
            window.focus(&focus, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            assert!(viewer.has_unsaved_note(cx));
            viewer.handle_undo_redo(false, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.editor.composing(),
            "Undo on an emptied existing note must keep it open"
        );
        assert!(
            viewer.editor.draft_focus(cx).unwrap().is_focused(window),
            "focus must stay inside the open note"
        );
        assert_eq!(viewer.note_draft(cx).unwrap().text, "Original");
        assert!(viewer.edit_snapshot().unwrap().1.can_redo());
    });

    // Redo restores "" while still keeping the note open.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.handle_undo_redo(true, window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(viewer.editor.composing());
        assert_eq!(viewer.note_draft(cx).unwrap().text, "");
    });

    // Case 2: Existing note with unsaved moved text and empty field undo stack.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.handle_undo_redo(false, window, cx);
            let saved = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-undo")
                .unwrap()
                .clone();
            let mut draft = NoteDraft::editing(&saved).unwrap();
            draft.text = "Moved unsaved text".into();
            viewer.restore_note_for_test(draft, cx);
            let focus = viewer.editor.draft_focus(cx).unwrap();
            window.focus(&focus, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.handle_undo_redo(false, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.editor.composing(),
            "Undo on an existing moved note must keep it open"
        );
        assert!(viewer.editor.draft_focus(cx).unwrap().is_focused(window));
        assert_eq!(viewer.note_draft(cx).unwrap().text, "Original");
    });

    fs::remove_dir_all(dir).unwrap();
}

fn saved_highlight(id: &str, text: &str) -> crate::history::annotations::Entity {
    let mut markup = saved_sticky_entity(id, 0, text);
    markup.kind = crate::history::annotations::Kind::TextMarkup;
    markup.identity.pdf_ref = Some("14 0 R".into());
    markup.fields = serde_json::json!({
        "subtype": "Highlight",
        "contents": text,
        "quadPoints": [{"left": 0.1, "top": 0.1, "width": 0.3, "height": 0.03}],
        "color": "#ffd400",
        "opacity": 0.5,
        "createdAt": 1,
        "modifiedAt": 1
    })
    .as_object()
    .unwrap()
    .clone();
    markup
}

#[gpui::test]
fn deleting_open_note_or_markup_comment_flushes_newly_typed_words_so_undo_restores_them(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("delete-note-preserves-typed-for-undo", cx);
    let sticky = saved_sticky_entity("n-del", 0, "Before");
    let clean_sticky = saved_sticky_entity("n-clean-del", 0, "Clean");
    let markup = saved_highlight("h-del", "Old comment");

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |viewer, cx| {
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |doc, cx| {
                let revision = doc.destination().to_string_lossy().into_owned();
                doc.edits
                    .as_mut()
                    .unwrap()
                    .import(vec![sticky, clean_sticky, markup], &revision)
                    .unwrap();
                cx.notify();
            });
        });
    });
    cx.run_until_parked();

    // 1. Existing sticky note with newly typed words -> Delete -> Undo restores newly typed words.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-del")
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
        });
    });
    cx.simulate_input(" + newly typed");
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| viewer.delete_open_note(window, cx));
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(!viewer.editor.composing());
        assert!(viewer.edit_snapshot().unwrap().1.get("n-del").is_none());
    });
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        let note = view
            .read(cx)
            .edit_snapshot()
            .unwrap()
            .1
            .get("n-del")
            .expect("Undo must restore deleted sticky note")
            .clone();
        assert_eq!(
            note.fields["contents"], "Before + newly typed",
            "Undo after deleting an edited sticky note must recover newly typed words"
        );
    });
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            view.read(cx)
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-del")
                .unwrap()
                .fields["contents"],
            "Before"
        );
    });

    // 2. Unchanged existing sticky note -> Delete records a single Undo step.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-clean-del")
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            viewer.delete_open_note(window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            assert!(
                viewer
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get("n-clean-del")
                    .is_none()
            );
            viewer.history(false, cx);
            assert_eq!(
                viewer
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get("n-clean-del")
                    .unwrap()
                    .fields["contents"],
                "Clean"
            );
            assert!(
                !viewer.edit_snapshot().unwrap().1.can_undo(),
                "deleting an unchanged note must add only one Undo step"
            );
        });
    });

    // 3. Brand-new uncommitted sticky note with typed words -> Delete -> clean diff + Undo restores it.
    let new_id = cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let fresh = NoteDraft::sticky(0, PAGE, [120., 620.], "#ffd400");
            let id = fresh.as_ref().unwrap().id().to_owned();
            viewer.open_draft(fresh, window, cx);
            id
        })
    });
    cx.simulate_input("Fresh words");
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| viewer.delete_open_note(window, cx));
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let edits = viewer.edit_snapshot().unwrap().1;
        assert!(edits.get(&new_id).is_none());
        assert!(
            !edits.dirty(),
            "deleting a never-saved sticky note must leave net document diff clean"
        );
    });
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        let note = view
            .read(cx)
            .edit_snapshot()
            .unwrap()
            .1
            .get(&new_id)
            .expect("Undo must restore deleted uncommitted sticky note")
            .clone();
        assert_eq!(note.fields["contents"], "Fresh words");
    });

    // 4. Markup comment with newly typed words -> Delete clears comment, Undo restores newly typed words.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("h-del")
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
        });
    });
    cx.simulate_input(" + appended");
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| viewer.delete_open_note(window, cx));
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(!viewer.editor.composing());
        assert_eq!(
            viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("h-del")
                .unwrap()
                .fields["contents"],
            ""
        );
    });
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            view.read(cx)
                .edit_snapshot()
                .unwrap()
                .1
                .get("h-del")
                .unwrap()
                .fields["contents"],
            "Old comment + appended",
            "Undo after deleting an edited markup comment must recover newly typed words"
        );
    });
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            view.read(cx)
                .edit_snapshot()
                .unwrap()
                .1
                .get("h-del")
                .unwrap()
                .fields["contents"],
            "Old comment"
        );
    });
    fs::remove_dir_all(dir).unwrap();
}

struct NoteStore {
    dir: std::path::PathBuf,
    store: crate::store::Store,
    shared: gpui::Entity<crate::workspace::document::SharedDocument>,
}

impl NoteStore {
    fn recover(
        &self,
        cx: &mut gpui::VisualTestContext,
    ) -> (PilotEdit, crate::pilot_edit::NoteDrafts) {
        let id = cx.read(|cx| {
            self.shared
                .read(cx)
                .directory()
                .expect("written checkpoint")
        });
        let directory = crate::store::directory::DocumentDirectory::open(&self.store, &id).unwrap();
        assert!(directory.snapshot().drafts.is_some());
        PilotEdit::recover(
            self.dir.join("sample.pdf"),
            &self.store,
            directory,
            "tab",
            |_| Some(PAGE),
        )
        .unwrap()
    }

    // Hold subsequent writes before observers can repair an incomplete first checkpoint.
    fn check_first_style_write(
        &self,
        view: &gpui::Entity<Viewer>,
        cx: &mut gpui::VisualTestContext,
        target: &str,
        key: &str,
        color: &str,
        words: &str,
    ) {
        cx.run_until_parked();
        assert_eq!(self.recover(cx).1["tab"].text, words);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.pick_color(color, cx));
            self.shared.update(cx, |doc, _| doc.paging = true);
        });
        cx.run_until_parked();
        let (history, notes) = self.recover(cx);
        assert_eq!(history.get(target).unwrap().fields[key], color);
        assert_eq!(notes["tab"].text, words);
        cx.update(|_, cx| {
            self.shared.update(cx, |doc, cx| {
                doc.paging = false;
                cx.notify();
            })
        });
        cx.run_until_parked();
    }
}

fn note_store(
    cx: &mut gpui::TestAppContext,
    entities: Vec<crate::history::annotations::Entity>,
) -> (
    NoteStore,
    gpui::Entity<Viewer>,
    &mut gpui::VisualTestContext,
) {
    use crate::{
        application::grant::Grant,
        viewport::tab::tests::{install, test_tab},
        workspace::document::SharedDocument,
    };
    use gpui::AppContext as _;
    let dir = crate::store::testing::scratch("note-checkpoint");
    let path = dir.join("sample.pdf");
    fs::write(&path, b"%PDF-1.4\n").unwrap();
    let grant = Grant::acquire(path.clone()).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    let revision = crate::engine::file_revision(&path).unwrap();
    let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
    edits.import(entities, &revision).unwrap();
    install(cx, Some(dir.clone()), Some(store.clone()));
    cx.update(crate::field::install);
    let shared = cx.update(|cx| {
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        crate::workspace::session::register(&shared, cx);
        shared
    });
    let (view, cx) =
        cx.add_window_view(|window, cx| test_tab("tab", shared.clone(), &grant, window, cx));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (NoteStore { dir, store, shared }, view, cx)
}

#[gpui::test]
fn style_edits_target_selected_annotation_or_open_markup_comment_while_note_is_open(
    cx: &mut gpui::TestAppContext,
) {
    let sticky = saved_sticky_entity("n-style", 0, "Sticky");
    let highlight = saved_highlight("h-style", "Comment");
    let mut shape = saved_sticky_entity("s-style", 0, "");
    shape.kind = crate::history::annotations::Kind::Shape;
    shape.identity.pdf_ref = Some("15 0 R".into());
    shape.fields = serde_json::json!({
        "tool": "rectangle",
        "rect": {"left": 0.2, "top": 0.2, "width": 0.2, "height": 0.15},
        "strokeColor": "#111111",
        "strokeWidth": 2.0,
        "opacity": 1.0,
        "fill": null,
        "createdAt": 1,
        "modifiedAt": 1
    })
    .as_object()
    .unwrap()
    .clone();

    let (disk, view, cx) = note_store(cx, vec![sticky, highlight, shape]);

    // 1. Open markup comment: color and opacity edits must apply to the highlight, not be dropped.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("h-style")
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
        });
    });
    cx.simulate_input(" unsaved");
    cx.run_until_parked();
    disk.check_first_style_write(&view, cx, "h-style", "color", "#2563eb", "Comment unsaved");
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.step_style("style-opacity-less", cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        let h = edits.get("h-style").unwrap();
        assert_eq!(
            h.fields["color"], "#2563eb",
            "color change must update the open markup comment's highlight"
        );
        assert!(
            (h.fields["opacity"].as_f64().unwrap() - 0.45).abs() < 0.001,
            "opacity change must update the open markup comment's highlight from 0.5 to 0.45, got {:?}",
            h.fields["opacity"]
        );
        assert_eq!(viewer.note_draft(cx).unwrap().text, "Comment unsaved");
        assert_eq!(
            viewer
                .editor
                .draft
                .as_ref()
                .unwrap()
                .note
                .annotation()
                .fields["color"],
            "#2563eb",
            "open markup comment accent color must update live"
        );
    });

    // 2. Sticky note open while a separate rectangle is selected: style edits must target the rectangle.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.cancel_note(window, cx);
            let entity = viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-style")
                .unwrap()
                .clone();
            viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            viewer.editor.select(Some("s-style".into()));
        });
    });
    cx.run_until_parked();
    cx.simulate_input(" draft");
    disk.check_first_style_write(
        &view,
        cx,
        "s-style",
        "strokeColor",
        "#dc2626",
        "Sticky draft",
    );
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            let controls = viewer.style_controls(cx).expect("shape style controls");
            assert!(
                controls.fill.is_some(),
                "inspector must show selected rectangle controls instead of open sticky note"
            );
            assert_eq!(viewer.current_color(cx), Some("#dc2626"));
            viewer.pick_fill(Some("#fef08a"), cx);
            viewer.step_style("style-opacity-less", cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let edits = viewer.edit_snapshot().unwrap().1;
        let rect = edits.get("s-style").unwrap();
        let note = edits.get("n-style").unwrap();
        assert_eq!(rect.fields["strokeColor"], "#dc2626");
        assert_eq!(rect.fields["fill"], "#fef08a");
        assert!(
            (rect.fields["opacity"].as_f64().unwrap() - 0.95).abs() < 0.001,
            "opacity change must update the selected rectangle from 1.0 to 0.95, got {:?}",
            rect.fields["opacity"]
        );
        assert_eq!(
            note.fields["color"], "#ffd400",
            "open sticky note must stay untouched when styling a different selected annotation"
        );
    });

    // 3. Re-selecting the open sticky note itself still recolors it live.
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some("n-style".into()));
            viewer.pick_color("#16a34a", cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(
            viewer
                .edit_snapshot()
                .unwrap()
                .1
                .get("n-style")
                .unwrap()
                .fields["color"],
            "#16a34a"
        );
        assert_eq!(viewer.current_color(cx), Some("#16a34a"));
    });
    fs::remove_dir_all(disk.dir).unwrap();
}

#[gpui::test]
fn sticky_delete_preserves_a_readable_checkpoint_at_the_utf16_limit(cx: &mut gpui::TestAppContext) {
    let note = saved_sticky_entity("limit", 0, "Saved");
    let (disk, view, cx) = note_store(cx, vec![note.clone()]);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.edit_draft(NoteDraft::editing(&note).unwrap(), window, cx);
        })
    });
    cx.simulate_input(" draft");
    cx.run_until_parked();
    assert_eq!(disk.recover(cx).1["tab"].text, "Saved draft");

    let limit = format!("{}😀", "a".repeat(999_998));
    let over = format!("{limit}x");
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let field = viewer.editor.draft.as_ref().unwrap().field.clone();
            field.update(cx, |f, cx| f.sync_text(&over, false, None, cx));
            viewer.delete_open_note(window, cx);
            assert_eq!(viewer.note_draft(cx).unwrap().text, over);
            assert_eq!(
                viewer.editor.feedback_state().unwrap().key(),
                "errors.workspace.recoveryNoteTooLong"
            );
            assert!(!viewer.edit_snapshot().unwrap().1.can_undo());
            // Correct it before drawing a million-character field.
            field.update(cx, |f, cx| f.sync_text(&limit, false, None, cx));
            viewer.delete_open_note(window, cx);
            assert!(!viewer.editor.composing());
        })
    });
    cx.run_until_parked();
    let (mut deleted, drafts) = disk.recover(cx);
    assert!(drafts.is_empty());
    deleted
        .import(
            vec![note],
            &crate::engine::file_revision(&disk.dir.join("sample.pdf")).unwrap(),
        )
        .unwrap();
    assert!(deleted.dirty() && deleted.get("limit").is_none());

    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    let (restored, _) = disk.recover(cx);
    assert_eq!(restored.get("limit").unwrap().fields["contents"], limit);
    fs::remove_dir_all(disk.dir).unwrap();
}

#[gpui::test]
fn deleting_a_shared_or_saved_comment_keeps_the_writing_step(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "comment-delete-after-share");
    let (view, shared, dir) = cx.read(|cx| {
        let v = views.read(cx);
        (v.a.clone(), v.shared.clone(), v.dir.clone())
    });
    let first = saved_highlight("shared", "A");
    let mut second = saved_highlight("saved", "");
    second.identity.pdf_ref = Some("15 0 R".into());
    let mut third = saved_highlight("emptied", "C");
    third.identity.pdf_ref = Some("16 0 R".into());
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = crate::engine::file_revision(&doc.destination()).unwrap();
            let edits = doc.edits.as_mut().unwrap();
            edits.import(vec![first, second, third], &revision).unwrap();
            edits.set_fake_publish_for_test();
            cx.notify();
        });
    });
    cx.run_until_parked();
    for (id, before, typed) in [
        ("shared", "A", "AB"),
        ("saved", "", "B"),
        ("emptied", "C", "CD"),
    ] {
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let edits = viewer.edit_snapshot().unwrap().1;
                viewer.edit_draft(
                    NoteDraft::editing(edits.get(id).unwrap()).unwrap(),
                    window,
                    cx,
                );
                let field = viewer.editor.draft.as_ref().unwrap().field.clone();
                field.update(cx, |f, cx| f.set_text(typed, window, cx));
                if id == "saved" {
                    viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
                } else {
                    viewer.share_open_note(window, cx);
                }
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(!viewer.has_unsaved_note(cx));
                assert_eq!(
                    viewer.edit_snapshot().unwrap().1.get(id).unwrap().fields["contents"],
                    typed
                );
                if id == "saved" {
                    assert!(!viewer.unsaved(cx));
                }
                if id == "emptied" {
                    let field = viewer.editor.draft.as_ref().unwrap().field.clone();
                    field.update(cx, |f, cx| f.set_text("", window, cx));
                }
                viewer.delete_open_note(window, cx);
            })
        });
        cx.run_until_parked();
        for (redo, expected) in [(false, typed), (false, before), (true, typed), (true, "")] {
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(redo, cx)));
            cx.run_until_parked();
            cx.read(|cx| {
                let edits = view.read(cx).edit_snapshot().unwrap().1;
                assert_eq!(edits.get(id).unwrap().fields["contents"], expected, "{id}");
            });
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn note_menu_recolors_only_its_target_and_group_inspector_updates_the_open_card(
    cx: &mut gpui::TestAppContext,
) {
    use crate::viewport::context_menu::CanvasChoice;

    let a = saved_sticky_entity("a", 0, "First");
    let mut b = saved_sticky_entity("b", 0, "Second");
    b.identity.pdf_ref = Some("11 0 R".into());
    let (disk, view, cx) = note_store(cx, vec![a.clone(), b]);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.edit_draft(NoteDraft::editing(&a).unwrap(), window, cx);
        })
    });
    cx.simulate_input(" draft");
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            window.focus(&viewer.focus, cx);
            assert!(viewer.select_all_annotations(cx));
            viewer.run_canvas_choice(
                CanvasChoice::SetAnnotationColor {
                    id: "a".into(),
                    color: "#ef4444",
                    generation: viewer.shown_generation(),
                },
                window,
                cx,
            );
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(edits.get("a").unwrap().fields["color"], "#ef4444");
            assert_eq!(edits.get("b").unwrap().fields["color"], "#ffd400");
            viewer.editor.tool = Some(Tool::Highlight);
            viewer.run_canvas_choice(
                CanvasChoice::SetAnnotationColor {
                    id: "a".into(),
                    color: "#3b82f6",
                    generation: viewer.shown_generation(),
                },
                window,
                cx,
            );
            assert_eq!(
                viewer.edit_snapshot().unwrap().1.get("a").unwrap().fields["color"],
                "#3b82f6"
            );
            viewer.editor.tool = None;
            assert!(viewer.select_all_annotations(cx));
            viewer.pick_color("#22c55e", cx);
        })
    });
    cx.run_until_parked();
    let (history, notes) = disk.recover(cx);
    for id in ["a", "b"] {
        assert_eq!(history.get(id).unwrap().fields["color"], "#22c55e");
    }
    assert_eq!(notes["tab"].text, "First draft");
    cx.read(|cx| {
        let draft = view.read(cx).note_draft(cx).unwrap();
        assert_eq!(draft.annotation().fields["color"], "#22c55e");
        assert_eq!(draft.text, "First draft");
    });
    fs::remove_dir_all(disk.dir).unwrap();
}

#[gpui::test]
fn a_clean_note_keeps_its_caret_composition_and_local_redo_when_tabs_sleep(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let note = saved_sticky_entity("editing", 0, "Saved");
    let (disk, view, cx) = note_store(cx, vec![note.clone()]);
    let field = cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.edit_draft(NoteDraft::editing(&note).unwrap(), window, cx);
            viewer.editor.draft.as_ref().unwrap().field.clone()
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            assert!(!viewer.is_eviction_protected(cx));
            field.update(cx, |f, cx| f.select_range_for_test(2, 2, window, cx));
            assert!(!viewer.release_cold(cx), "caret inside the text");
            field.update(cx, |f, cx| {
                f.sync_text("Earlier", true, None, cx);
                f.replace_and_mark_text_in_range(None, "Saved", None, window, cx);
            });
            assert!(!viewer.unsaved(cx));
            assert_eq!(field.read(cx).caret(), (5, 5));
            assert!(!viewer.release_cold(cx), "the preedit hides committed text");
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "", None, window, cx);
                assert_eq!(f.text(), "Earlier");
                f.sync_text("Saved", false, Some(window), cx);
            });
        })
    });
    cx.run_until_parked();
    let (undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-z", "ctrl-shift-z")
    };
    cx.simulate_input(" again");
    cx.run_until_parked();
    cx.simulate_keystrokes(undo);
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            assert_eq!(field.read(cx).text(), "Saved");
            assert!(!viewer.unsaved(cx));
            assert!(!viewer.release_cold(cx), "local Redo still has text");
        })
    });
    cx.simulate_keystrokes(redo);
    cx.run_until_parked();
    cx.update(|window, cx| {
        field.update(cx, |f, cx| {
            assert_eq!(f.text(), "Saved again");
            f.replace_text_in_range(Some(5..11), "", window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            assert_eq!(field.read(cx).caret(), (5, 5));
            assert!(!viewer.unsaved(cx));
            assert!(!viewer.release_cold(cx), "local Undo still has text");
        })
    });
    cx.simulate_keystrokes(undo);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| field.read(cx).text().to_owned()),
        "Saved again"
    );
    fs::remove_dir_all(disk.dir).unwrap();
}

#[gpui::test]
fn deleting_a_never_written_blank_note_closes_it_without_an_error(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("delete-blank-note", cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.open_draft(
                NoteDraft::sticky(0, PAGE, [120., 620.], "#ffd400"),
                window,
                cx,
            );
            viewer.delete_open_note(window, cx);
            assert!(!viewer.editor.composing());
            assert!(viewer.editor.feedback_state().is_none());
            assert!(!viewer.edit_snapshot().unwrap().1.can_undo());
            assert!(!viewer.unsaved(cx));
        })
    });
    fs::remove_dir_all(dir).unwrap();
}
