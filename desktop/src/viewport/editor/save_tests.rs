use super::{
    Action, BusyKind, Command, FailedSave, NoteDraft, PilotEdit, SaveReceipt, Tool, Viewer,
};
use crate::pilot_edit::Saved;
use crate::shell::commands::Origin;
use crate::viewport::tab::tests::{PAGE, editable_tab, linked};
use crate::workspace::document::SaveKind;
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
    cx.simulate_accessibility_activation();
    let saved = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let label = cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings
                .text("status.allSaved");
            crate::ui::a11y_nodes(window)
                .into_iter()
                .filter(|(_, node)| {
                    node["aria"]["role"] == "Status" && node["aria"]["value"] == label
                })
                .map(|(_, node)| node["accesskit_id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        })
    };
    let bounds = crate::viewport::tab::tests::page_bounds(&view, cx).unwrap();
    let at = |x: f32, y: f32| bounds.origin + gpui::point(gpui::px(x), gpui::px(y));
    let draw = |y: f32, viewer: &mut crate::viewport::Viewer, cx: &mut gpui::Context<_>| {
        assert!(viewer.stroke_from(at(40., y)), "the pen draws");
        viewer.stroke_to(at(70., y + 20.));
        viewer.stroke_end(cx);
    };
    cx.update(|window, cx| {
        crate::shell::settings::Settings::set_preference(
            crate::shell::settings::PreferenceEdit::AnnotationKeepActive(true),
            cx,
        );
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
    assert!(saved(cx).is_empty(), "the newer stroke has not been saved");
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
    let announcement = saved(cx);
    assert_eq!(announcement.len(), 1, "one complete Save message");
    assert_eq!(saved(cx), announcement, "a redraw keeps the same live node");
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
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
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
            viewer.publish_with_receipt(FailedSave::Save, None, cx);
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
                    viewer.save_refused_intent(error, SaveKind::Repair, cx);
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
fn writer_exit_keeps_edits_without_suggesting_a_different_folder(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("writer-exited", cx);
    view.update(cx, |viewer, cx| {
        leave_open_edit(viewer, cx);
        viewer.save_refused(
            crate::engine::Error::new("exited", "engine exited without a reply"),
            cx,
        );
        let toast = viewer
            .collect_toasts("t", &cx.entity(), cx)
            .into_iter()
            .find(|t| t.id.as_ref() == "viewer-editor-t")
            .unwrap();
        assert!(viewer.unsaved(cx));
        assert_eq!(
            toast.title.as_ref(),
            "Your changes could not be written into the PDF. They remain open here."
        );
        assert!(
            !toast
                .actions
                .iter()
                .any(|a| a.id.as_ref() == "save-refusal-as")
        );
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

fn click_save_status(cx: &mut gpui::VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let button = cx.debug_bounds("status-save-state").unwrap();
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn status_click_cannot_switch_to_another_panes_save(cx: &mut gpui::TestAppContext) {
    use crate::viewport::tab::tests::test_tab;
    use gpui::AppContext as _;
    let (dir, view, cx) = editable_tab("stale-status-save", cx);
    let source = dir.join("sample.pdf");
    let original = fs::read(&source).unwrap();
    let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
    let other = cx.update(|window, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        cx.new(|cx| test_tab("other", shared, &grant, window, cx))
    });
    cx.update(|_, cx| view.update(cx, leave_open_edit));
    for next in [SaveKind::Save, SaveKind::SaveAs] {
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let chooser = open_chooser(viewer, cx);
                viewer.save_as_choice_failed(
                    chooser,
                    crate::engine::Error::new("dialog", "failed"),
                    None,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("status-save-state").unwrap();
        let at = gpui::point(button.right() - gpui::px(8.), button.center().y);
        cx.simulate_mouse_down(at, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.update(|window, cx| {
            other.update(cx, |viewer, cx| {
                viewer.save_refused_intent(crate::engine::Error::new("io", "other"), next, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_mouse_up(at, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(!cx.did_prompt_for_new_path());
        // The red dot is shared. Even a fresh click here must not retry the other pane's command.
        click_save_status(cx);
        assert!(!cx.did_prompt_for_new_path());
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("status.saveFailed")
            );
            assert_eq!(viewer.editor.last_publish_target, None);
            assert!(viewer.edit_snapshot().unwrap().1.dirty());
        });
        assert_eq!(fs::read(&source).unwrap(), original);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn failed_save_as_dialog_or_probe_asks_again_without_writing(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("save-as-choice-failed", cx);
    let source = dir.join("sample.pdf");
    let original = fs::read(&source).unwrap();
    cx.update(|_, cx| view.update(cx, leave_open_edit));
    for dialog in [true, false] {
        if dialog {
            // The test platform's picker only returns Ok. Supply the other outcome here.
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    let chooser = open_chooser(viewer, cx);
                    viewer.save_as_choice_failed(
                        chooser,
                        crate::engine::Error::new("dialog", "picker unavailable"),
                        None,
                        cx,
                    );
                })
            });
        } else {
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
            cx.run_until_parked();
            // An invalid path fails the actual witness probe before publication.
            cx.simulate_new_path_selection(|_| Some(dir.join("bad\0name.pdf")));
        }
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(
                viewer
                    .shared()
                    .unwrap()
                    .read(cx)
                    .failed_save
                    .map(|failure| failure.kind),
                Some(SaveKind::SaveAs)
            );
            let toast = viewer
                .collect_toasts("t", &view, cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-editor-t")
                .unwrap();
            assert_eq!(toast.actions.len(), 1);
            assert_eq!(toast.actions[0].id.as_ref(), "save-refusal-as");
        });
        click_save_status(cx);
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.edit_snapshot().unwrap().1.dirty());
            assert_eq!(viewer.editor.last_publish_target, None);
        });
        assert_eq!(fs::read(&source).unwrap(), original);
    }
    fs::remove_dir_all(dir).unwrap();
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
        ("signed", &dir, None, false),
        ("refused", &root, None, false),
        (
            "ordinary-retry",
            &dir,
            Some(("s3-copied", disk_full)),
            false,
        ),
        ("disk-full", &dir, Some(("s3-copied", disk_full)), false),
        ("uncertain", &dir, Some(("s4-replaced", interrupted)), true),
    ] {
        let source = dir.join(format!("{case}.pdf"));
        let copy = folder.join(format!("{case}-copy.pdf"));
        if case == "signed" {
            crate::pilot_edit::protected_process_tests::signature_field(&source, true);
        } else {
            fs::write(&source, crate::whiteboard::build_blank_pdf(4)).unwrap();
        }
        let original = fs::read(&source).unwrap();
        let edited = [original.as_slice(), EDIT].concat();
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
        if case == "signed" {
            directory.protect_signed_original(&source).unwrap();
        }
        drop(directory);
        let directory = DocumentDirectory::open(&store, case).unwrap();
        let (mut edits, notes) =
            PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
        // The inert reader never reports the blank PDF's annotation inventory.
        // Finish that read before clicking Save or Save As in the status bar.
        let revision = crate::engine::file_revision(&edits.working().unwrap().path).unwrap();
        edits.import(Vec::new(), &revision).unwrap();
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

        if case == "signed" {
            for cancel in [true, false] {
                cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save(cx)));
                cx.run_until_parked();
                assert_eq!(fs::read(&source).unwrap(), original);
                assert!(cx.did_prompt_for_new_path());
                assert!(cx.read(|cx| view.read(cx).shared().unwrap().read(cx).requires_save_as));
                cx.simulate_new_path_selection(|_| (!cancel).then(|| copy.clone()));
                cx.run_until_parked();
                assert_eq!(fs::read(&source).unwrap(), original);
                assert_eq!(
                    cx.read(|cx| view.read(cx).shared().unwrap().read(cx).dirty()),
                    cancel
                );
                assert_eq!(copy.exists(), !cancel);
            }
            assert_eq!(fs::read(&copy).unwrap(), edited);
            let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
            cx.run_until_parked();
            continue;
        }
        if let Some((point, error)) = fault {
            hooks::on(point, move || Err(error()));
        }
        if case == "ordinary-retry" {
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save(cx)));
        } else {
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
            cx.run_until_parked();
            cx.simulate_new_path_selection(|_| Some(copy.clone()));
        }
        cx.run_until_parked();
        hooks::clear();
        cx.read(|cx| {
            let shared = view.read(cx).shared().unwrap().read(cx);
            assert!(shared.save_failed() && shared.dirty(), "{case}");
            assert_eq!(shared.destination(), source, "{case}");
        });
        assert_eq!(fs::read(&source).unwrap(), original, "{case}");
        assert_eq!(copy.exists(), copied, "{case}");

        if case == "ordinary-retry" {
            click_save_status(cx);
        } else {
            if case == "refused" {
                click_save_status(cx);
                assert!(cx.did_prompt_for_new_path());
                cx.simulate_new_path_selection(|_| None);
                cx.run_until_parked();
                assert_eq!(fs::read(&source).unwrap(), original);
                assert!(!copy.exists());
            }
            // Explicit Save still publishes to the original.
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save(cx)));
            cx.run_until_parked();
        }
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
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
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
    for (moves, cancel) in [(false, false), (true, true), (true, false)] {
        let copy = dir.join(format!("copy-{moves}-{cancel}.pdf"));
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
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(copy.clone()));
        cx.run_until_parked();
        assert_eq!(cx.did_prompt_for_new_path(), moves);
        if moves {
            assert_eq!(fs::read(&copy).unwrap(), b"approved");
            if cancel {
                hooks::clear();
                cx.simulate_new_path_selection(|_| None);
                cx.run_until_parked();
                cx.read(|cx| {
                    let viewer = view.read(cx);
                    let shared = viewer.shared().unwrap().read(cx);
                    assert_eq!(
                        shared.failed_save.map(|failure| failure.kind),
                        Some(SaveKind::SaveAs)
                    );
                    // Windows may name the same temporary folder by its short name.
                    assert_eq!(
                        fs::canonicalize(shared.destination()).unwrap(),
                        fs::canonicalize(&source).unwrap()
                    );
                    assert!(viewer.editor.notice.is_none());
                });
                assert_eq!(fs::read(&source).unwrap(), original);
                assert_eq!(fs::read(&copy).unwrap(), b"approved");
                let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
                cx.run_until_parked();
                continue;
            }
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
    let mut wait = cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            viewer.agent_save(&Default::default(), window, cx)
        })
    });
    cx.run_until_parked();
    let answer = cx.update(|_, cx| (wait.poll)(cx)).unwrap().unwrap();
    cx.read(|cx| {
        let viewer = a.read(cx);
        let told = viewer.editor.feedback_state().map(|n| n.key());
        let other = (outcome() == Saved::LostRights).then_some("errors.save.savedLostRights");
        assert_eq!(told, other);
        let toasts = viewer.collect_toasts("tab-1", &a, cx);
        let shown = |id: &str| toasts.iter().any(|toast| toast.id.as_ref() == id);
        assert!(shown("viewer-recovered-tab-1"));
        assert_eq!(shown("viewer-editor-tab-1"), other.is_some());
        // An assistant that waits for this Save learns the same.
        assert!(viewer.agent_tab(cx).dirty);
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
        assert!(b.read(cx).unsaved_notes(cx).is_empty());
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
            assert_eq!(viewer.editor.snapshots(cx).count(), 1);
            viewer.edit_draft(sticky("Before moving"), window, cx);
            let focus = viewer.focus_state(window, cx);
            assert!(!Action::Reader(Command::Undo).state(focus).enabled);
            viewer.run_action(Action::NextPage, Origin::Toolbar, window, cx);
            assert_eq!(viewer.page, 2);
            assert_eq!(viewer.editor.snapshots(cx).count(), 2);
            assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 2);
        })
    });
    fs::remove_dir_all(dir).unwrap();
}

/// Both views actually reopen each saved revision. A second Save from the
/// draft owner must include the label once without reverting the first edit.
#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn draft_commands_sibling_save_waits_for_the_focused_label(cx: &mut gpui::TestAppContext) {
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
    assert_eq!(first, revision);
    assert_eq!(PilotEdit::read_annotations(&path).unwrap().len(), 2);
    cx.update(|window, cx| {
        assert!(a.read(cx).unsaved(cx));
        assert_eq!(
            a.read(cx).editor.feedback_state().map(|n| n.key()),
            Some("errors.annotation.finishNote")
        );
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
    assert!(saved.iter().any(|e| {
        e.fields
            .get("contents")
            .is_some_and(|v| v == "Already committed")
    }));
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
            viewer.save_and_close(
                Scope::Tab,
                Changes::default(),
                crate::viewport::controls::Saving::Save,
                window,
                cx,
            );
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
                viewer.save_and_close(
                    Scope::Tab,
                    Changes::default(),
                    crate::viewport::controls::Saving::Save,
                    window,
                    cx,
                );
                assert!(viewer.editor.busy(), "the label is being shaped");
                assert!(viewer.controls.closing.is_some());
                match way {
                    "removed" => viewer.discard_open_note(cx),
                    "document closed" => viewer.close(cx),
                    _ => {
                        let shared = viewer.shared().unwrap().clone();
                        shared.update(cx, |doc, cx| {
                            doc.edit_note("another", cx.entity_id(), label, cx).unwrap()
                        });
                    }
                }
            })
        });
        // The worker has not returned yet.
        view.update_in(cx, |viewer, _, _| {
            assert!(viewer.editor.active().is_none(), "{way}");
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
        let field = view.read(cx).editor.active().unwrap().field.clone();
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
        let field = viewer.editor.active().unwrap().field.read(cx);
        assert_eq!(field.text(), "Hello");
        assert_eq!(
            field.caret(),
            (1, 3),
            "Save must preserve caret and selection"
        );
        assert!(
            viewer.unsaved_notes(cx).is_empty(),
            "saved text must no longer count as unsaved draft"
        );
        let edits = viewer.edit_snapshot().unwrap().1;
        assert_eq!(edits.live().count(), 1);
        assert_eq!(edits.live().next().unwrap().fields["contents"], "Hello");
    });

    // 2. Typing more marks the note unsaved again; second Save keeps it open too.
    cx.update(|window, cx| {
        let field = view.read(cx).editor.active().unwrap().field.clone();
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
            let field = viewer.editor.active().unwrap().field.clone();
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
fn minimizing_an_untouched_note_after_a_linked_undo_keeps_redo(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "note-minimize-linked-undo");
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (
            views.a.clone(),
            views.b.clone(),
            views.shared.clone(),
            views.dir.clone(),
        )
    });
    let note_id = "saved-note-minimize";
    let contents = |cx: &gpui::VisualTestContext| {
        cx.read(|cx| {
            let (_, edits) = b.read(cx).edit_snapshot().unwrap();
            edits.get(note_id).unwrap().fields["contents"].clone()
        })
    };
    cx.update(|window, cx| {
        window.activate_window();
        shared.update(cx, |doc, cx| {
            let revision = doc.destination().to_string_lossy().into_owned();
            let edits = doc.edits.as_mut().unwrap();
            edits
                .import(vec![saved_sticky_entity(note_id, 0, "Old")], &revision)
                .unwrap();
            edits.set_fake_publish_for_test();
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let (_, edits) = viewer.edit_snapshot().unwrap();
            let draft = NoteDraft::editing(edits.get(note_id).unwrap()).unwrap();
            viewer.edit_draft(draft, window, cx);
            let field = viewer.editor.active().unwrap().field.clone();
            field.update(cx, |f, cx| f.set_text("New", window, cx));
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(contents(cx), "New");
    cx.update(|_, cx| b.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    assert_eq!(contents(cx), "Old");

    // What the card's minimize button runs.
    cx.update(|window, cx| a.update(cx, |viewer, cx| viewer.escape_note(window, cx)));
    cx.run_until_parked();
    cx.read(|cx| assert!(!a.read(cx).editor.composing()));
    assert_eq!(contents(cx), "Old", "the untouched card wrote its text");
    cx.update(|_, cx| b.update(cx, |viewer, cx| viewer.history(true, cx)));
    cx.run_until_parked();
    assert_eq!(contents(cx), "New", "minimizing cleared Redo");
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
            let field = viewer.editor.active().unwrap().field.clone();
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
            let draft = viewer.editor.active_mut().unwrap();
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
            .active()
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
            let field = viewer.editor.active().unwrap().field.clone();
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
                    false,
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
            doc.commit_pages_for_test(map, vec![saved_sticky_entity(note_id, 0, "Other page")], cx);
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
            let field = viewer.editor.active().unwrap().field.clone();
            field.update(cx, |f, cx| f.set_text("New", window, cx));
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            let field = viewer.editor.active().unwrap().field.clone();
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
        let draft = viewer.editor.active().expect("card must stay open");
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
        let field = a.read(cx).editor.active().unwrap().field.clone();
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
        let draft = viewer.editor.active().expect("label stays open");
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
            doc.commit_pages_for_test(
                delete_map,
                vec![saved_label_entity(label_id, 0, "Other page")],
                cx,
            );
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
            let draft = a.read(cx).editor.active().unwrap();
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
                let field = viewer.editor.active().unwrap().field.clone();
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
            let field = viewer.editor.active().unwrap().field.clone();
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
            let field = viewer.editor.active().unwrap().field.clone();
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
                let field = viewer.editor.active().unwrap().field.clone();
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
fn online_only_save_as_always_requires_a_fresh_choice_after_another_pane_fails(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "online-save-as");
    let (a, b, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.b.clone(), views.dir.clone())
    });
    let original = fs::read(dir.join("pages.pdf")).unwrap();
    let copy = dir.join("copy.pdf");
    let choose = cx.update(|window, cx| {
        a.update(cx, |viewer, cx| {
            viewer.edit_draft(sticky("unsaved text"), window, cx);
            viewer.save_refused_intent(
                crate::engine::Error::new("online-only", "offline"),
                SaveKind::SaveAs,
                cx,
            );
            let toast = viewer
                .collect_toasts("a", &cx.entity(), cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-editor-a")
                .unwrap();
            let strings = &cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings;
            assert!(
                toast
                    .title
                    .as_ref()
                    .starts_with(strings.text("errors.file.onlineOnly"))
            );
            assert_eq!(toast.actions.len(), 1);
            let action = toast.actions.into_iter().next().unwrap();
            assert_eq!(action.label.as_ref(), strings.text("toolbar.saveAs"));
            action.on_click
        })
    });
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            viewer.save_refused_intent(
                crate::engine::Error::new("online-only", "offline"),
                SaveKind::Save,
                cx,
            );
        });
        choose(window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = a.read(cx);
        assert!(viewer.edit_snapshot().unwrap().1.live().any(|e| {
            e.fields
                .get("contents")
                .is_some_and(|v| v == "unsaved text")
        }));
        assert!(viewer.edit_snapshot().unwrap().1.dirty());
        assert_eq!(viewer.editor.last_publish_target, None);
    });
    assert_eq!(fs::read(dir.join("pages.pdf")).unwrap(), original);
    assert!(!copy.exists() && !dir.join("other.pdf").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn save_as_witness_error_classifies_online_only_and_offers_save_as_without_retry(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("save-as-witness-online", cx);
    let target = dir.join("remote-copy.pdf");
    fs::write(&target, b"%PDF-1.4\n").unwrap();
    {
        let _online = crate::application::online::FakeOnline::mark(&target);
        assert_eq!(
            super::classify_save_as_choice_error(&target, std::io::ErrorKind::TimedOut.into()).code,
            "online-only"
        );
        assert_eq!(
            super::classify_save_as_choice_error(&target, std::io::ErrorKind::StorageFull.into())
                .code,
            "disk-full"
        );
        assert_eq!(
            super::classify_save_as_choice_error(
                &target,
                std::io::ErrorKind::PermissionDenied.into()
            )
            .code,
            "permission-denied"
        );
    }
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.save_refused_intent(
                crate::engine::Error::new("online-only", "remote-copy offline"),
                SaveKind::SaveAs,
                cx,
            );
            let toast = viewer
                .collect_toasts("t", &cx.entity(), cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-editor-t")
                .unwrap();
            let action_ids: Vec<&str> = toast.actions.iter().map(|a| a.id.as_ref()).collect();
            assert_eq!(
                action_ids,
                vec!["save-refusal-as"],
                "witness failure without an approved destination fact must offer Save As only, not Retry"
            );
        });
    });
    fs::remove_dir_all(dir).unwrap();
}

/// No lock can be used, so no known name is written, neither the document's own nor the one that was picked. The
/// notice offers a copy under a name of its own, and Retry asks for the picked name again: it never writes the
/// document's own file.
#[gpui::test]
fn a_save_without_a_lock_offers_a_copy_and_retry_repeats_what_failed(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::{
        directory::{Change, DocumentDirectory, Init, Mutation, Name},
        name_locks,
    };
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document, session::Session};
    use gpui::AppContext as _;

    const EDIT: &[u8] = b"\n% edit\n%%EOF\n";
    let dir = crate::store::testing::scratch("save-without-a-lock");
    let dir = crate::store::fsio::resolve_destination(&dir).unwrap();
    let original = crate::whiteboard::build_blank_pdf(4);
    let edited = [original.as_slice(), EDIT].concat();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        let settings = cx.global_mut::<crate::shell::settings::Settings>();
        settings.active.optimize_pdf_on_save_as = false;
    });
    for takes_a_copy in [false, true] {
        let case = if takes_a_copy { "copy" } else { "again" };
        let state = dir.join(format!("state-{case}"));
        let common = state.join(name_locks::COMMON);
        let source = dir.join(format!("{case}.pdf"));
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
        let (mut edits, notes) =
            PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
        edits.import(vec![], "").unwrap();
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
        let click = |action: usize, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                let toasts = view.read(cx).collect_toasts("tab-1", &view, cx);
                let toast = { toasts }
                    .into_iter()
                    .find(|toast| toast.id.as_ref() == "viewer-editor-tab-1")
                    .expect("the refusal stays");
                let ids: Vec<_> = toast.actions.iter().map(|it| it.id.to_string()).collect();
                assert_eq!(ids, ["save-new-copy", "save-again"]);
                (toast.actions[action].on_click)(window, cx);
            });
            cx.run_until_parked();
        };

        fs::create_dir_all(&common).unwrap();
        name_locks::begin(&state);
        let picked = dir.join(format!("{case}-picked.pdf"));
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(picked.clone()));
        cx.run_until_parked();
        assert!(!picked.exists());

        let written = if takes_a_copy {
            let copies = dir.join("copies");
            fs::create_dir(&copies).unwrap();
            for (action, chosen) in [(0, None), (1, Some(copies.clone()))] {
                click(action, cx);
                assert!(cx.did_prompt_for_paths());
                cx.simulate_path_prompt_response(move |options| {
                    assert!(options.directories && !options.files);
                    chosen.map(|folder| vec![folder])
                });
                cx.run_until_parked();
                if action == 0 {
                    // Now the folder dialog itself fails. Retry still asks for a folder.
                    cx.update(|_, cx| {
                        view.update(cx, |viewer, cx| {
                            let chooser = open_chooser(viewer, cx);
                            let error = crate::engine::Error::new("dialog", "no dialog");
                            viewer.new_copy_folder_chosen(
                                chooser,
                                Err(error),
                                "Copy.pdf".into(),
                                None,
                                cx,
                            );
                        })
                    });
                    cx.run_until_parked();
                }
            }
            let copy = fs::read_dir(&copies)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let name = copy.file_name().unwrap().to_string_lossy().into_owned();
            assert!(name.ends_with(").pdf"), "{name}");
            copy
        } else {
            // Given up, asked again, and now the lock can be used.
            click(1, cx);
            cx.simulate_new_path_selection(|_| None);
            cx.run_until_parked();
            assert_eq!(fs::read(&source).unwrap(), original);
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
            cx.run_until_parked();
            cx.simulate_new_path_selection(|_| Some(picked.clone()));
            cx.run_until_parked();
            fs::remove_dir(&common).unwrap();
            click(1, cx);
            assert!(cx.did_prompt_for_new_path());
            cx.simulate_new_path_selection(|_| Some(picked.clone()));
            cx.run_until_parked();
            picked
        };
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(fs::read(&written).unwrap(), edited);
        cx.read(|cx| {
            let shared = view.read(cx).shared().unwrap().read(cx);
            assert_eq!(shared.destination(), written);
            assert!(!shared.save_failed() && !shared.dirty());
        });
        // Opening the saved file would start a real reader, whose thread this test's scheduler does not allow.
        let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

/// Two views of one document, each with the notice of its own failed Save. Retry repeats what its notice tells
/// of. When the other view has saved or been refused since, a Save writes nothing, a copy asks for no folder, and
/// a Save As still only asks where to go. `Save a copy` follows the same rule beside every refusal.
#[gpui::test]
fn retry_belongs_to_the_save_its_notice_tells_of(cx: &mut gpui::TestAppContext) {
    let refused = || {
        crate::engine::Error::new("publication", "no lock")
            .with_reason(crate::engine::UserReason::SaveUnknown("/state".into()))
    };
    let (views, cx) = linked(cx, "retry-of-its-own-save");
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        let (a, b) = (views.a.clone(), views.b.clone());
        (a, b, views.shared.clone(), views.dir.clone())
    });
    cx.update(|_, cx| {
        a.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                .unwrap();
            viewer.commit_edits(edits, cx);
        });
    });
    cx.run_until_parked();
    enum Since {
        Nothing,
        Refused(SaveKind),
        Saved,
    }
    let cases = [
        ("alone", SaveKind::Save, Since::Nothing),
        (
            "Save As since",
            SaveKind::Save,
            Since::Refused(SaveKind::SaveAs),
        ),
        ("Save since", SaveKind::Save, Since::Refused(SaveKind::Save)),
        (
            "copy since",
            SaveKind::Save,
            Since::Refused(SaveKind::NewCopy),
        ),
        ("saved since", SaveKind::Save, Since::Saved),
        ("Save As", SaveKind::SaveAs, Since::Refused(SaveKind::Save)),
        ("Save As, saved since", SaveKind::SaveAs, Since::Saved),
        ("copy alone", SaveKind::NewCopy, Since::Nothing),
        ("copy", SaveKind::NewCopy, Since::Refused(SaveKind::Save)),
        (
            "copy, copy since",
            SaveKind::NewCopy,
            Since::Refused(SaveKind::NewCopy),
        ),
        ("copy, saved since", SaveKind::NewCopy, Since::Saved),
    ];
    let clicks = (cases.iter()).flat_map(|case| [(case, "save-new-copy"), (case, "save-again")]);
    for ((case, own, since), button) in clicks {
        let own = *own;
        let is_alone = matches!(since, Since::Nothing);
        let is_copy = button == "save-new-copy" || own == SaveKind::NewCopy;
        let writes = is_alone && !is_copy;
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.save_refused_intent(refused(), own, cx);
                viewer.editor.last_publish_target = None;
            });
            match since {
                Since::Nothing => {}
                Since::Refused(other) => b.update(cx, |viewer, cx| {
                    viewer.save_refused_intent(refused(), *other, cx);
                }),
                Since::Saved => shared.update(cx, |shared, cx| shared.clear_save_failure(cx)),
            }
            let toasts = a.read(cx).collect_toasts("tab-a", &a, cx);
            let action = { toasts }
                .into_iter()
                .flat_map(|toast| toast.actions)
                .find(|action| action.id.as_ref() == button)
                .expect(case);
            (action.on_click)(window, cx);
        });
        let target = cx.read(|cx| a.read(cx).editor.last_publish_target.clone());
        cx.run_until_parked();
        let (new_path, folder) = (cx.did_prompt_for_new_path(), cx.did_prompt_for_paths());
        assert_eq!(target, writes.then_some(None), "{case}, {button}");
        let asks_a_name = own == SaveKind::SaveAs && !is_copy;
        assert_eq!(new_path, asks_a_name, "{case}, {button}");
        assert_eq!(folder, is_copy && is_alone, "{case}, {button}");
        if new_path {
            cx.simulate_new_path_selection(|_| None);
        }
        if folder {
            cx.simulate_path_prompt_response(|_| None);
        }
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(a.read(cx).editor.last_publish_target.is_some(), writes));
        assert_eq!(fs::read(dir.join("pages.pdf")).unwrap(), b"%PDF-1.4\n");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn a_cancelled_new_picker_disarms_an_ordinary_retry(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("cancel-disarms-retry", cx);
    view.update_in(cx, |viewer, window, cx| {
        leave_open_edit(viewer, cx);
        viewer.save_refused(crate::engine::Error::new("io", "failed"), cx);
        viewer.run_action(Action::Reader(Command::SaveAs), Origin::Menu, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    click_save_status(cx);
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.editor.last_publish_target, None);
        assert!(viewer.shared().unwrap().read(cx).dirty());
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn a_superseded_retry_cannot_continue_after_protection(cx: &mut gpui::TestAppContext) {
    superseded_retry(false, cx);
}

#[gpui::test]
fn a_superseded_retry_cannot_stop_ocr(cx: &mut gpui::TestAppContext) {
    superseded_retry(true, cx);
}

fn superseded_retry(ocr: bool, cx: &mut gpui::TestAppContext) {
    use crate::viewport::tab::tests::test_tab;
    use gpui::AppContext as _;
    let (dir, view, cx) = editable_tab("save-retry-question", cx);
    let grant = crate::application::grant::Grant::acquire(dir.join("sample.pdf")).unwrap();
    let other = cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            leave_open_edit(viewer, cx);
            viewer.save_refused(crate::engine::Error::new("io", "failed"), cx);
        });
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, cx| {
            if ocr {
                doc.ocr.begin(crate::ocr::session::Run::new(
                    Default::default(),
                    crate::ocr::chooser::Pages::All { count: 4 },
                    Default::default(),
                ));
                doc.ocr.status =
                    crate::ocr::session::Status::Running(crate::ocr::run::Phase::Processing {
                        done: 1,
                        total: 4,
                    });
            } else {
                doc.protected = true;
            }
            cx.notify();
        });
        cx.new(|cx| test_tab("other", shared, &grant, window, cx))
    });
    cx.run_until_parked();
    click_save_status(cx);
    cx.update(|window, cx| {
        assert!(view.read(cx).dialog_kind().is_some());
        other.update(cx, |viewer, cx| {
            let chooser = open_chooser(viewer, cx);
            viewer.save_as_choice_failed(
                chooser,
                crate::engine::Error::new("dialog", "failed"),
                None,
                cx,
            );
        });
        view.update(cx, |viewer, cx| {
            viewer.activate_row(if ocr { 1 } else { 3 }, 1, window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.editor.last_publish_target, None);
        assert!(!ocr || viewer.ocr_reading(cx));
        assert_eq!(
            viewer.shared().unwrap().read(cx).failed_save.unwrap().kind,
            SaveKind::SaveAs
        );
    });
    fs::remove_dir_all(dir).unwrap();
}

/// The question about protection waits between the notice of a refused copy and its folder. Another view that was
/// refused meanwhile has the newer attempt.
#[gpui::test]
fn a_superseded_copy_asks_for_no_folder_after_protection(cx: &mut gpui::TestAppContext) {
    use crate::viewport::tab::tests::test_tab;
    use gpui::AppContext as _;
    const CONTINUE: usize = 2;
    let (dir, view, cx) = editable_tab("copy-retry-question", cx);
    let grant = crate::application::grant::Grant::acquire(dir.join("sample.pdf")).unwrap();
    let other = cx.update(|window, cx| {
        view.update(cx, leave_open_edit);
        let shared = view.read(cx).shared().unwrap().clone();
        cx.new(|cx| test_tab("other", shared, &grant, window, cx))
    });
    for is_superseded in [false, true] {
        view.update_in(cx, |viewer, window, cx| {
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |doc, _| {
                doc.protected = true;
                doc.forget_unprotected_answers();
            });
            let chooser = open_chooser(viewer, cx);
            let error = crate::engine::Error::new("dialog", "no dialog");
            viewer.new_copy_folder_chosen(chooser, Err(error), "Copy.pdf".into(), None, cx);
            viewer.ask_new_copy(window, cx);
            assert_eq!(viewer.dialog_kind(), Some("unprotected"));
        });
        if is_superseded {
            other.update(cx, |viewer, cx| {
                let chooser = open_chooser(viewer, cx);
                let error = crate::engine::Error::new("dialog", "failed");
                viewer.save_as_choice_failed(chooser, error, None, cx);
            });
        }
        view.update_in(cx, |viewer, window, cx| {
            viewer.activate_row(CONTINUE, 1, window, cx);
            assert!(viewer.dialog_kind().is_none());
        });
        cx.run_until_parked();
        assert_eq!(cx.did_prompt_for_paths(), !is_superseded);
        if !is_superseded {
            cx.simulate_path_prompt_response(|_| None);
            cx.run_until_parked();
        }
        cx.read(|cx| assert_eq!(view.read(cx).editor.last_publish_target, None));
    }
    fs::remove_dir_all(dir).unwrap();
}

/// The drive of the new file dies right after its Save As. A finished Save asks it nothing more. Only after a
/// conflict is it asked whether another file took the name, and no answer leaves the refusal with its Save As.
#[gpui::test]
fn a_drive_that_dies_after_a_save_as_holds_nothing_back(cx: &mut gpui::TestAppContext) {
    use crate::store::{drill::testing as hooks, reach::drills::Dead};
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document::SharedDocument, session::Session};
    use gpui::AppContext as _;
    use std::{cell::RefCell, rc::Rc};
    let dir = crate::store::testing::scratch("save-as-dead-drive");
    let dir = crate::store::fsio::resolve_destination(&dir).unwrap();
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
    // A conflict whose reader has gone on in another view meanwhile asks nothing either.
    for (is_conflict, is_overtaken) in [(false, false), (true, false), (true, true)] {
        let copy = dir.join(format!("copy-{is_conflict}-{is_overtaken}.pdf"));
        fs::write(&copy, b"approved").unwrap();
        let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
        let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let shared =
                cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx));
            let view = cx.new(|cx| {
                let mut viewer = test_tab("save-as-dead-drive", shared, &grant, window, cx);
                viewer.document.as_mut().unwrap().revision = revision.clone().into();
                viewer
            });
            crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
        });
        let view = cx.update(|_, cx| host.read(cx).viewer());
        cx.refresh().unwrap();
        cx.run_until_parked();
        let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

        let dead = Rc::new(RefCell::new(None));
        let (dies, target) = (dead.clone(), copy.clone());
        // The refused Save is over for every view before its drive is asked.
        let is_settled = Rc::new(std::cell::Cell::new(false));
        let (sees, settled) = (is_settled.clone(), is_settled);
        let _seen = cx.update(|_, cx| {
            let shared = view.read(cx).shared().unwrap().clone();
            cx.observe(&shared, move |shared, cx| {
                sees.set(shared.read(cx).save_failed());
            })
        });
        hooks::on("save-as-compared", move || {
            assert!(settled.get());
            *dies.borrow_mut() = Some(Dead::new(&target));
            Ok(())
        });
        if is_conflict {
            // Another program replaces the file after the reader agreed to it.
            let target = copy.clone();
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    let fact = crate::store::witness::choice(&target)
                        .unwrap()
                        .map(|(f, _)| f);
                    fs::write(&target, b"of another program").unwrap();
                    let intent = FailedSave::SaveAs {
                        path: target,
                        fact,
                        content: None,
                    };
                    viewer.publish_with_receipt(intent, None, cx);
                    if is_overtaken {
                        let shared = viewer.shared().unwrap().clone();
                        shared.update(cx, |shared, cx| {
                            shared.refuse_save(SaveKind::NewCopy, None, cx);
                        });
                    }
                });
            });
        } else {
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
            cx.run_until_parked();
            cx.simulate_new_path_selection(|_| Some(copy.clone()));
        }
        cx.run_until_parked();
        hooks::clear();
        let was_asked = dead.borrow_mut().take().is_some();
        crate::store::reach::drills::next_start(&copy);
        assert_eq!(was_asked, is_conflict && !is_overtaken);
        cx.read(|cx| {
            let viewer = view.read(cx);
            let shared = viewer.shared().unwrap().read(cx);
            assert_eq!(shared.save_failed(), is_conflict);
            if is_overtaken {
                let failed = shared.failed_save.unwrap();
                assert_eq!((failed.kind, failed.owner), (SaveKind::NewCopy, None));
            }
            if is_conflict {
                let notice = viewer.editor.notice.as_ref().map(|notice| notice.key());
                assert!(
                    matches!(
                        notice,
                        Some("errors.save.originalChanged" | "errors.save.fileChanged")
                    ),
                    "{notice:?}"
                );
            }
        });
        let expected = if is_conflict {
            &b"of another program"[..]
        } else {
            &original[..]
        };
        assert_eq!(fs::read(&copy).unwrap(), expected);
        // Opening the copy would start a real reader, whose thread this test's scheduler does not allow.
        let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

/// A Save of pane A runs when the reader chooses a place for a copy in pane B. Then that Save fails. It tells so in
/// its own pane, and what B has chosen stays: Retry asks for a copy and never writes the document's own file.
#[gpui::test]
fn an_older_save_that_fails_leaves_the_newer_choice_of_a_copy(cx: &mut gpui::TestAppContext) {
    use crate::store::{
        directory::{Change, DocumentDirectory, Init, Mutation, Name},
        name_locks,
    };
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document, session::Session};
    use gpui::AppContext as _;

    let dir = crate::store::testing::scratch("older-save-fails");
    let dir = crate::store::fsio::resolve_destination(&dir).unwrap();
    let original = crate::whiteboard::build_blank_pdf(4);
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    for (case, chosen) in [
        ("save-as", Some(SaveKind::SaveAs)),
        ("new-copy", Some(SaveKind::NewCopy)),
        ("still-looking", None),
    ] {
        let state = dir.join(format!("state-{case}"));
        let common = state.join(name_locks::COMMON);
        let source = dir.join(format!("{case}.pdf"));
        fs::write(&source, &original).unwrap();
        let mut directory = DocumentDirectory::create(
            &store,
            Name::File("sample.pdf"),
            Some(case.into()),
            Init::Destination(&source),
        )
        .unwrap();
        directory
            .mutate(None, Mutation::new(Change::Append(b"\n% edit\n%%EOF\n")))
            .unwrap();
        drop(directory);
        let directory = DocumentDirectory::open(&store, case).unwrap();
        let (mut edits, notes) =
            PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
        edits.import(vec![], "").unwrap();
        let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
        let shared = cx.update(|cx| document::recovered(source.clone(), edits, notes, cx));
        let (host, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut viewer = test_tab("b", shared.clone(), &grant, window, cx);
                viewer.document.as_mut().unwrap().revision = "".into();
                viewer
            });
            crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
        });
        let b = cx.update(|_, cx| host.read(cx).viewer());
        let a = cx.update(|window, cx| {
            cx.new(|cx| {
                let mut viewer = test_tab("a", shared.clone(), &grant, window, cx);
                viewer.document.as_mut().unwrap().revision = "".into();
                viewer
            })
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

        // No lock can be used, so the Save of A really fails.
        fs::create_dir_all(&common).unwrap();
        name_locks::begin(&state);
        let copy = dir.join(format!("{case}-copy.pdf"));
        let theirs = cx.update(|_, cx| {
            a.update(cx, |viewer, cx| {
                viewer.publish_with_receipt(FailedSave::Save, None, cx);
            });
            assert!(shared.read(cx).saving, "{case}");
            let serial = shared.update(cx, |shared, cx| shared.admit_copy(cx));
            b.update(cx, |viewer, cx| {
                viewer.editor.copy_choice = Some(serial);
                let path = copy.clone();
                match chosen {
                    Some(SaveKind::SaveAs) => {
                        let intent = FailedSave::SaveAs {
                            path,
                            fact: None,
                            content: None,
                        };
                        viewer.publish_with_receipt(intent, None, cx);
                    }
                    Some(_) => viewer.publish_with_receipt(FailedSave::NewCopy(path), None, cx),
                    None => {}
                }
            });
            shared.read(cx).failed_save
        });
        assert_eq!(theirs.map(|failed| failed.kind), chosen, "{case}");
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(!shared.read(cx).saving, "{case}");
            assert!(a.read(cx).editor.notice.is_some(), "A tells of its Save");
            assert_eq!(a.read(cx).editor.failed, None, "{case}");
            assert_eq!(shared.read(cx).failed_save, theirs, "{case}");
            assert_eq!(shared.read(cx).unresolved_copy, chosen.is_some());
        });
        // Now the document's own file could be written.
        fs::remove_dir(&common).unwrap();
        // Clicking Retry on A's notice never writes the original either.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.editor.last_publish_target = None;
                viewer.save_again(window, cx);
                assert_eq!(viewer.editor.last_publish_target, None, "{case}");
            });
        });
        cx.run_until_parked();
        if let Some(kind) = chosen {
            click_save_status(cx);
            let asked = (cx.did_prompt_for_new_path(), cx.did_prompt_for_paths());
            let is_folder = kind == SaveKind::NewCopy;
            assert_eq!(asked, (!is_folder, is_folder), "{case}");
            if is_folder {
                cx.simulate_path_prompt_response(|_| None);
            } else {
                cx.simulate_new_path_selection(|_| None);
            }
            cx.run_until_parked();
        }
        assert_eq!(fs::read(&source).unwrap(), original, "{case}");
        assert!(!copy.exists(), "{case}");
        let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

/// In linked panes, A's Save finishes well while B's newer Save As is still looking at a slow share. A settles its
/// bytes and reports its own outcome, without advancing the chooser or clearing B's authority: when B's share then
/// goes silent, B's failure, Retry, and close protection stay.
#[gpui::test]
fn an_older_save_that_succeeds_keeps_a_newer_save_as_failure_and_retry(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::{
        directory::{Change, DocumentDirectory, Init, Mutation, Name},
        name_locks,
        reach::drills,
    };
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{
        close::{Confirmations, Decision, Scope},
        document,
        session::Session,
    };
    use gpui::AppContext as _;

    let dir = crate::store::testing::scratch("older-save-succeeds");
    let dir = crate::store::fsio::resolve_destination(&dir).unwrap();
    let original = crate::whiteboard::build_blank_pdf(4);
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    let state = dir.join("state");
    fs::create_dir_all(&state).unwrap();
    name_locks::begin(&state);

    let source = dir.join("sample.pdf");
    let slow_copy = dir.join("slow-share.pdf");
    fs::write(&source, &original).unwrap();
    fs::write(&slow_copy, b"of the reader").unwrap();
    let mut directory = DocumentDirectory::create(
        &store,
        Name::File("sample.pdf"),
        Some("older-save-succeeds".into()),
        Init::Destination(&source),
    )
    .unwrap();
    directory
        .mutate(None, Mutation::new(Change::Append(b"\n% edit\n%%EOF\n")))
        .unwrap();
    drop(directory);
    let directory = DocumentDirectory::open(&store, "older-save-succeeds").unwrap();
    let (mut edits, notes) =
        PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
    edits.import(vec![], "").unwrap();
    let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
    let shared = cx.update(|cx| document::recovered(source.clone(), edits, notes, cx));
    let (host, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut viewer = test_tab("b", shared.clone(), &grant, window, cx);
            viewer.document.as_mut().unwrap().revision = "".into();
            viewer
        });
        crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
    });
    let b = cx.update(|_, cx| host.read(cx).viewer());
    let a = cx.update(|window, cx| {
        cx.new(|cx| {
            let mut viewer = test_tab("a", shared.clone(), &grant, window, cx);
            viewer.document.as_mut().unwrap().revision = "".into();
            viewer
        })
    });
    cx.simulate_accessibility_activation();
    cx.refresh().unwrap();
    cx.run_until_parked();
    let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

    let (receipt_a, mut wait_a) = SaveReceipt::new("save unfinished");
    let (receipt_b, mut wait_b) = SaveReceipt::new("save-as unfinished");
    let (tx_b, rx_b) = futures::channel::oneshot::channel();
    let (release_b_check, wait_b_check) = futures::channel::oneshot::channel();
    super::CHOICE_GATE.with(|cell| *cell.borrow_mut() = Some(wait_b_check));
    cx.update(|_, cx| {
        b.update(cx, |viewer, cx| {
            viewer.pick_save_as_from(rx_b, None, Some(receipt_b), cx);
        });
    });
    cx.run_until_parked();

    let drive = drills::Dead::in_reads(&slow_copy);
    cx.update(|_, cx| {
        tx_b.send(Ok(Some(slow_copy.clone()))).unwrap();
        a.update(cx, |viewer, cx| {
            viewer.publish_with_receipt(FailedSave::Save, Some(receipt_a), cx);
        });
        assert!(shared.read(cx).saving);
    });
    cx.run_until_parked();

    // B admitted its Save As choice while A was saving, and A finished well while B's slow-share check waits.
    assert!(matches!(cx.update(|_, cx| (wait_a.poll)(cx)), Some(Ok(_))));
    assert!(cx.update(|_, cx| (wait_b.poll)(cx)).is_none());
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(!doc.saving);
        assert!(!doc.dirty(), "A's Save settled its bytes");
        assert!(
            doc.was_overtaken(),
            "B must admit its Save As choice while A's Save is still running"
        );
        assert_eq!(b.read(cx).editor.busy, Some(BusyKind::Saving));
    });

    // Now B's slow-share check expires without finishing in time.
    release_b_check.send(()).unwrap();
    cx.run_until_parked();
    drive.answer();
    drills::next_start(&slow_copy);

    assert!(matches!(cx.update(|_, cx| (wait_b.poll)(cx)), Some(Err(_))));
    let b_owner = cx.read(|cx| (b.entity_id(), b.read(cx).document.as_ref().unwrap().id));
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(
            doc.unresolved_copy,
            "B's failed Save As keeps close protection"
        );
        let failed = doc.failed_save.expect("B's failure must be recorded");
        assert_eq!(
            (failed.kind, failed.owner),
            (SaveKind::SaveAs, Some(b_owner))
        );
        let viewer_b = b.read(cx);
        assert_eq!(
            viewer_b.editor.notice.as_ref().map(|notice| notice.key()),
            Some("errors.save.choiceTimedOut")
        );
        assert_eq!(viewer_b.editor.failed, Some(failed));
    });
    click_save_status(cx);
    assert!(
        cx.did_prompt_for_new_path(),
        "Retry still opens Save As for B"
    );
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            leave_open_edit(viewer, cx);
            assert_eq!(
                viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx),
                Decision::Prompted
            );
        });
        window.draw(cx).clear(cx);
        let strings = &cx.global::<super::Settings>().active.strings;
        let nodes = crate::ui::a11y_nodes(window);
        let retry_copy = strings.text("status.retryCopy");
        assert!(
            nodes
                .values()
                .any(|node| node["aria"]["role"] == "Button" && node["aria"]["label"] == retry_copy),
            "close dialog must still offer {retry_copy}"
        );
    });
    assert_eq!(fs::read(&slow_copy).unwrap(), b"of the reader");
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    let _ = fs::remove_dir_all(dir);
}

/// In linked panes, B opens its chooser without picking a name yet while A's Save As is running; A then fails with
/// a conflict. A tells of its conflict in its own pane, asks no question over B's open chooser, and leaves B's
/// chooser as the newest authority.
#[gpui::test]
fn an_older_save_that_fails_while_another_chooser_is_open_asks_nothing_over_it(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::{name_locks, reach::drills};
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{
        close::{Confirmations, Decision, Scope},
        document::SharedDocument,
        session::Session,
    };
    use gpui::AppContext as _;

    let dir = crate::store::testing::scratch("older-save-open-chooser");
    let dir = crate::store::fsio::resolve_destination(&dir).unwrap();
    let original = crate::whiteboard::build_blank_pdf(4);
    let source = dir.join("sample.pdf");
    let target = dir.join("target.pdf");
    let slow_copy = dir.join("slow-share.pdf");
    fs::write(&source, &original).unwrap();
    fs::write(&target, b"approved").unwrap();
    fs::write(&slow_copy, b"of the reader").unwrap();
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .optimize_pdf_on_save_as = false;
    });
    let state = dir.join("state");
    fs::create_dir_all(&state).unwrap();
    name_locks::begin(&state);

    let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let shared = cx.update(|cx| {
        cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx))
    });
    let (host, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut viewer = test_tab("b", shared.clone(), &grant, window, cx);
            viewer.document.as_mut().unwrap().revision = revision.clone().into();
            viewer
        });
        crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
    });
    let b = cx.update(|_, cx| host.read(cx).viewer());
    let a = cx.update(|window, cx| {
        cx.new(|cx| {
            let mut viewer = test_tab("a", shared.clone(), &grant, window, cx);
            viewer.document.as_mut().unwrap().revision = revision.clone().into();
            viewer
        })
    });
    cx.simulate_accessibility_activation();
    cx.refresh().unwrap();
    cx.run_until_parked();
    let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

    let (receipt_a, mut wait_a) = SaveReceipt::new("save-as conflict unfinished");
    let (receipt_b, mut wait_b) = SaveReceipt::new("chooser B unfinished");
    let (tx_b, rx_b) = futures::channel::oneshot::channel();
    let fact = crate::store::witness::choice(&target)
        .unwrap()
        .map(|(f, _)| f);
    fs::write(&target, b"of another program").unwrap();
    cx.update(|_, cx| {
        a.update(cx, |viewer, cx| {
            let intent = FailedSave::SaveAs {
                path: target.clone(),
                fact,
                content: None,
            };
            viewer.publish_with_receipt(intent, Some(receipt_a), cx);
        });
        assert!(shared.read(cx).saving);
        b.update(cx, |viewer, cx| {
            viewer.pick_save_as_from(rx_b, None, Some(receipt_b), cx);
        });
    });
    cx.run_until_parked();

    assert!(matches!(cx.update(|_, cx| (wait_a.poll)(cx)), Some(Err(_))));
    assert!(
        !cx.did_prompt_for_new_path(),
        "A must not open a Save As chooser over B's open chooser"
    );
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(!doc.saving);
        assert_eq!(doc.failed_save, None, "A must not overwrite shared failure");
        assert!(!doc.unresolved_copy);
        let viewer_a = a.read(cx);
        assert!(!viewer_a.editor.busy());
        assert_eq!(viewer_a.editor.failed, None);
        assert!(viewer_a.editor.notice.is_some());
        assert_eq!(b.read(cx).editor.busy, Some(BusyKind::Picker));
    });

    // B's still-open chooser fails without ever picking a name: B still holds the newest authority.
    tx_b.send(Err(anyhow::anyhow!("no dialog"))).unwrap();
    cx.run_until_parked();
    assert!(matches!(cx.update(|_, cx| (wait_b.poll)(cx)), Some(Err(_))));
    let b_owner = cx.read(|cx| (b.entity_id(), b.read(cx).document.as_ref().unwrap().id));
    cx.read(|cx| {
        let doc = shared.read(cx);
        let failed = doc.failed_save.expect("B's chooser failure recorded");
        assert_eq!(
            (failed.kind, failed.owner),
            (SaveKind::SaveAs, Some(b_owner))
        );
        assert!(doc.unresolved_copy);
        assert_eq!(b.read(cx).editor.failed, Some(failed));
    });
    click_save_status(cx);
    assert!(cx.did_prompt_for_new_path(), "Retry opens Save As for B");
    let drive = drills::Dead::in_reads(&slow_copy);
    cx.simulate_new_path_selection(|_| Some(slow_copy.clone()));
    cx.run_until_parked();
    drive.answer();
    drills::next_start(&slow_copy);
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(
            doc.failed_save.map(|f| (f.kind, f.owner)),
            Some((SaveKind::SaveAs, Some(b_owner)))
        );
        assert!(doc.unresolved_copy);
    });
    cx.update(|window, cx| {
        b.update(cx, |viewer, cx| {
            leave_open_edit(viewer, cx);
            assert_eq!(
                viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx),
                Decision::Prompted
            );
        });
        window.draw(cx).clear(cx);
        let strings = &cx.global::<super::Settings>().active.strings;
        let nodes = crate::ui::a11y_nodes(window);
        let retry_copy = strings.text("status.retryCopy");
        assert!(
            nodes
                .values()
                .any(|node| node["aria"]["role"] == "Button" && node["aria"]["label"] == retry_copy),
            "close dialog must still offer {retry_copy}"
        );
    });
    assert_eq!(fs::read(&target).unwrap(), b"of another program");
    assert_eq!(fs::read(&slow_copy).unwrap(), b"of the reader");
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    let _ = fs::remove_dir_all(dir);
}

/// The reader picked a file, and its drive stops before the app has looked at it. The tab does not wait for ever,
/// nothing is written, and Save As asks again.
#[gpui::test]
fn a_chosen_name_whose_drive_stops_is_given_up(cx: &mut gpui::TestAppContext) {
    use crate::store::reach::drills;
    let (dir, view, cx) = editable_tab("save-as-silent-choice", cx);
    let picked = dir.join("picked.pdf");
    fs::write(&picked, b"of the reader").unwrap();
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            leave_open_edit(viewer, cx);
            viewer.save_as_with_receipt(None, cx);
        })
    });
    cx.run_until_parked();
    let drive = drills::Dead::in_reads(&picked);
    cx.simulate_new_path_selection(|_| Some(picked.clone()));
    cx.run_until_parked();
    drive.answer();
    drills::next_start(&picked);
    cx.read(|cx| {
        let viewer = view.read(cx);
        let notice = viewer.editor.notice.as_ref();
        assert_eq!(
            notice.map(|notice| notice.key()),
            Some("errors.save.choiceTimedOut")
        );
        let strings = &cx.global::<super::Settings>().active.strings;
        let rendered = notice.unwrap().render(strings);
        assert!(
            rendered.contains("did not finish in time")
                && !rendered.contains("drive of this file does not answer"),
            "chooser timeout must say the check did not finish in time: {rendered}"
        );
        assert!(!viewer.editor.busy());
        assert_eq!(viewer.editor.last_publish_target, None);
        let failed = viewer.shared().unwrap().read(cx).failed_save;
        assert_eq!(failed.map(|failed| failed.kind), Some(SaveKind::SaveAs));
    });
    assert_eq!(fs::read(&picked).unwrap(), b"of the reader");
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn close_after_a_failed_copy_asks_for_a_new_destination(cx: &mut gpui::TestAppContext) {
    use crate::workspace::close::{Confirmations, Decision, Scope};
    let (dir, view, cx) = editable_tab("close-failed-copy", cx);
    cx.simulate_accessibility_activation();
    view.update_in(cx, |viewer, window, cx| {
        leave_open_edit(viewer, cx);
        let chooser = open_chooser(viewer, cx);
        viewer.save_as_choice_failed(
            chooser,
            crate::engine::Error::new("dialog", "failed"),
            None,
            cx,
        );
        assert_eq!(
            viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx),
            Decision::Prompted
        );
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let strings = &cx.global::<super::Settings>().active.strings;
        let nodes = crate::ui::a11y_nodes(window);
        for label in [
            strings.text("status.retryCopy").to_owned(),
            strings
                .text("status.saveOriginal")
                .replace("{name}", "\u{2068}sample.pdf\u{2069}"),
        ] {
            assert!(
                nodes
                    .values()
                    .any(|node| node["aria"]["role"] == "Button" && node["aria"]["label"] == label),
                "{label}"
            );
        }
    });
    let button = cx.debug_bounds("dialog-button-1").unwrap();
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    view.update_in(cx, |viewer, window, cx| {
        assert_eq!(viewer.editor.last_publish_target, None);
        assert!(viewer.shared().unwrap().read(cx).dirty());
        assert_eq!(
            viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx),
            Decision::Prompted
        );
        viewer.activate_row(2, 1, window, cx);
        assert_eq!(viewer.editor.last_publish_target, Some(None));
    });
    cx.run_until_parked();
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn a_superseded_retry_cannot_write_after_shaping_a_label(cx: &mut gpui::TestAppContext) {
    use crate::viewport::tab::tests::test_tab;
    use gpui::AppContext as _;
    let (dir, view, cx) = editable_tab("retry-label", cx);
    let grant = crate::application::grant::Grant::acquire(dir.join("sample.pdf")).unwrap();
    let _watch = cx.update(|window, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        let other = cx.new(|cx| test_tab("other", shared, &grant, window, cx));
        view.update(cx, |viewer, cx| {
            let mut label = NoteDraft::new(0, PAGE, [45., 200., 320., 260.], 22.).unwrap();
            label.text = "Keep this text".into();
            viewer.edit_draft(label, window, cx);
            viewer.save_refused(crate::engine::Error::new("io", "failed"), cx);
        });
        let mut pending = Some(other);
        cx.observe(&view, move |view, cx| {
            if view.read(cx).editor.busy == Some(super::BusyKind::Other)
                && let Some(other) = pending.take()
            {
                other.update(cx, |viewer, cx| {
                    let chooser = open_chooser(viewer, cx);
                    viewer.save_as_choice_failed(
                        chooser,
                        crate::engine::Error::new("dialog", "failed"),
                        None,
                        cx,
                    );
                });
            }
        })
    });
    cx.run_until_parked();
    click_save_status(cx);
    cx.read(|cx| {
        let viewer = view.read(cx);
        let shared = viewer.shared().unwrap().read(cx);
        assert_eq!(shared.edits.as_ref().unwrap().live().count(), 1);
        assert_eq!(viewer.editor.last_publish_target, None);
        assert_eq!(shared.failed_save.unwrap().kind, SaveKind::SaveAs);
    });
    fs::remove_dir_all(dir).unwrap();
}

/// A copy in a folder follows the rules of a Save As: its chooser ends the authority of an earlier Retry, and after
/// it failed a close never saves by itself, but asks for a folder again or names the original.
#[gpui::test]
fn a_failed_folder_copy_keeps_its_own_chooser(cx: &mut gpui::TestAppContext) {
    use crate::workspace::close::{Confirmations, Decision, Scope};
    let (dir, view, cx) = editable_tab("folder-copy", cx);
    let original = fs::read(dir.join("sample.pdf")).unwrap();
    let nothing_written = |cx: &mut gpui::VisualTestContext| {
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.editor.last_publish_target, None);
            assert!(viewer.shared().unwrap().read(cx).dirty());
        });
        assert_eq!(fs::read(dir.join("sample.pdf")).unwrap(), original);
    };
    let give_up_the_folder = |cx: &mut gpui::VisualTestContext| {
        assert!(cx.did_prompt_for_paths());
        assert!(!cx.did_prompt_for_new_path());
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files);
            None
        });
        cx.run_until_parked();
    };

    // An ordinary Save failed, and then the reader asked for a copy.
    view.update_in(cx, |viewer, window, cx| {
        leave_open_edit(viewer, cx);
        viewer.save_refused(crate::engine::Error::new("io", "failed"), cx);
        viewer.ask_new_copy(window, cx);
    });
    cx.run_until_parked();
    give_up_the_folder(cx);
    click_save_status(cx);
    nothing_written(cx);

    // The folder dialog itself failed.
    view.update(cx, |viewer, cx| {
        let chooser = open_chooser(viewer, cx);
        let error = crate::engine::Error::new("dialog", "no dialog");
        viewer.new_copy_folder_chosen(chooser, Err(error), "Copy.pdf".into(), None, cx);
    });
    click_save_status(cx);
    give_up_the_folder(cx);
    nothing_written(cx);

    view.update_in(cx, |viewer, window, cx| {
        assert_eq!(
            viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx),
            Decision::Prompted
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let button = cx.debug_bounds("dialog-button-1").unwrap();
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    give_up_the_folder(cx);
    nothing_written(cx);
    view.update_in(cx, |viewer, window, cx| {
        assert!(viewer.controls.closing.is_none(), "the tab stays");
        // The original is written only by the button that names it.
        assert_eq!(
            viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx),
            Decision::Prompted
        );
        viewer.activate_row(2, 1, window, cx);
        assert_eq!(viewer.editor.last_publish_target, Some(None));
    });
    cx.run_until_parked();
    fs::remove_dir_all(dir).unwrap();
}

fn open_chooser(viewer: &Viewer, cx: &mut gpui::Context<Viewer>) -> u64 {
    viewer
        .shared()
        .unwrap()
        .clone()
        .update(cx, |doc, cx| doc.open_chooser(cx))
}

/// The tab showed another document when the folder dialog failed: the window tells of it, and the document still
/// has a copy to decide on.
#[gpui::test]
fn a_folder_dialog_that_fails_without_its_tab_is_told_by_the_window(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("folder-copy-detached", cx);
    let shared = cx.read(|cx| view.read(cx).shared().unwrap().clone());
    cx.update(|_, cx| {
        let chooser = shared.update(cx, |shared, cx| shared.open_chooser(cx));
        let shared = shared.clone();
        cx.spawn(async move |cx| {
            let error = crate::engine::Error::new("dialog", "no dialog");
            Viewer::detached_choice_error(&shared, SaveKind::NewCopy, chooser, &error, None, cx);
        })
        .detach();
    });
    cx.run_until_parked();
    shared.read_with(cx, |shared, _| {
        assert!(shared.unresolved_copy);
        let failed = shared.failed_save.unwrap();
        assert_eq!((failed.kind, failed.owner), (SaveKind::NewCopy, None));
    });
    // A late detached error from an older chooser leaves the newer failure untouched.
    let kept = shared.read_with(cx, |shared, _| shared.failed_save);
    cx.update(|_, cx| {
        let older = shared.update(cx, |shared, cx| shared.open_chooser(cx));
        let _newer = shared.update(cx, |shared, cx| shared.open_chooser(cx));
        let shared = shared.clone();
        cx.spawn(async move |cx| {
            let error = crate::engine::Error::new("drive-silent", "silent");
            Viewer::detached_choice_error(&shared, SaveKind::SaveAs, older, &error, None, cx);
        })
        .detach();
    });
    cx.run_until_parked();
    shared.read_with(cx, |shared, _| {
        assert_eq!(shared.failed_save, kept);
    });
    fs::remove_dir_all(dir).unwrap();
}

/// Window A has a Save As or Save a copy chooser open. In window B the reader chooses another copy and either
/// fails or finishes. Then A's chooser ends with an error, whether A is still open or has closed: A tells its
/// own window and finishes its receipt, while B's shared failure, unresolved-copy flag, and Retry stay untouched.
#[gpui::test]
fn an_older_chooser_that_fails_leaves_the_newer_attempt_alone(cx: &mut gpui::TestAppContext) {
    use crate::store::{
        directory::{Change, DocumentDirectory, Init, Mutation, Name},
        name_locks,
    };
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document, session::Session};
    use gpui::AppContext as _;

    let dir = crate::store::testing::scratch("older-chooser-fails");
    let dir = crate::store::fsio::resolve_destination(&dir).unwrap();
    let original = crate::whiteboard::build_blank_pdf(4);
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    let mut index = 0usize;
    for a_kind in [SaveKind::SaveAs, SaveKind::NewCopy] {
        for a_detached in [false, true] {
            for b_finishes in [false, true] {
                index += 1;
                let case = format!("case-{index}-{a_kind:?}-{a_detached}-{b_finishes}");
                let state = dir.join(format!("state-{index}"));
                let common = state.join(name_locks::COMMON);
                let source = dir.join(format!("source-{index}.pdf"));
                fs::write(&source, &original).unwrap();
                let mut directory = DocumentDirectory::create(
                    &store,
                    Name::File("sample.pdf"),
                    Some(case.as_str().into()),
                    Init::Destination(&source),
                )
                .unwrap();
                directory
                    .mutate(None, Mutation::new(Change::Append(b"\n% edit\n%%EOF\n")))
                    .unwrap();
                drop(directory);
                let directory = DocumentDirectory::open(&store, &case).unwrap();
                let (mut edits, notes) =
                    PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
                edits.import(vec![], "").unwrap();
                let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
                let shared = cx.update(|cx| document::recovered(source.clone(), edits, notes, cx));
                let win_a = cx.add_window(|window, cx| {
                    let view = cx.new(|cx| {
                        let mut viewer = test_tab("a", shared.clone(), &grant, window, cx);
                        viewer.document.as_mut().unwrap().revision = "".into();
                        viewer
                    });
                    crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
                });
                let a = win_a.update(cx, |host, _, _| host.viewer()).unwrap();
                let (host_b, cx) = cx.add_window_view(|window, cx| {
                    let view = cx.new(|cx| {
                        let mut viewer = test_tab("b", shared.clone(), &grant, window, cx);
                        viewer.document.as_mut().unwrap().revision = "".into();
                        viewer
                    });
                    crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
                });
                let b = cx.update(|_, cx| host_b.read(cx).viewer());
                cx.refresh().unwrap();
                cx.run_until_parked();
                let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

                let b_kind = if a_kind == SaveKind::SaveAs {
                    SaveKind::NewCopy
                } else {
                    SaveKind::SaveAs
                };
                if !b_finishes && b_kind == SaveKind::SaveAs {
                    fs::create_dir_all(&common).unwrap();
                } else {
                    fs::create_dir_all(&state).unwrap();
                }
                name_locks::begin(&state);

                // 1. Window A opens its chooser with a receipt and keeps it open.
                let (receipt_a, mut wait_a) = SaveReceipt::new("chooser unfinished");
                let (tx_a_path, tx_a_folder) = match a_kind {
                    SaveKind::SaveAs => {
                        let (tx, rx) = futures::channel::oneshot::channel();
                        cx.update(|_, cx| {
                            a.update(cx, |viewer, cx| {
                                viewer.pick_save_as_from(rx, None, Some(receipt_a), cx);
                            });
                        });
                        (Some(tx), None)
                    }
                    _ => {
                        let (tx, rx) = futures::channel::oneshot::channel();
                        cx.update(|_, cx| {
                            a.update(cx, |viewer, cx| {
                                viewer.save_new_copy_from(rx, Some(receipt_a), cx);
                            });
                        });
                        (None, Some(tx))
                    }
                };
                assert_eq!(cx.read(|cx| a.read(cx).editor.busy), Some(BusyKind::Picker));

                // 2. Window B chooses the opposite kind of copy and either fails or finishes.
                let b_copy = dir.join(format!("b-copy-{index}.pdf"));
                let b_folder = dir.join(format!("b-folder-{index}"));
                if b_finishes {
                    fs::create_dir_all(&b_folder).unwrap();
                } else {
                    // A regular file at the chosen folder makes Save a copy fail on every platform.
                    fs::write(&b_folder, b"not a folder").unwrap();
                }
                match b_kind {
                    SaveKind::SaveAs => {
                        let (tx, rx) = futures::channel::oneshot::channel();
                        cx.update(|_, cx| {
                            b.update(cx, |viewer, cx| {
                                viewer.pick_save_as_from(rx, None, None, cx);
                            });
                        });
                        tx.send(Ok(Some(b_copy.clone()))).unwrap();
                    }
                    _ => {
                        let (tx, rx) = futures::channel::oneshot::channel();
                        cx.update(|_, cx| {
                            b.update(cx, |viewer, cx| {
                                viewer.save_new_copy_from(rx, None, cx);
                            });
                        });
                        tx.send(Ok(Some(vec![b_folder.clone()]))).unwrap();
                    }
                }
                cx.run_until_parked();

                let b_owner =
                    cx.read(|cx| (b.entity_id(), b.read(cx).document.as_ref().unwrap().id));
                let kept = cx.read(|cx| {
                    let doc = shared.read(cx);
                    assert!(!doc.saving, "{case}");
                    if b_finishes {
                        assert_eq!(doc.failed_save, None, "{case}");
                        assert!(!doc.unresolved_copy, "{case}");
                        assert!(!doc.dirty(), "{case}");
                    } else {
                        let failed = doc.failed_save.expect("B failure recorded");
                        assert_eq!(
                            (failed.kind, failed.owner),
                            (b_kind, Some(b_owner)),
                            "{case}"
                        );
                        assert!(doc.unresolved_copy, "{case}");
                    }
                    doc.failed_save
                });

                // 3. Optionally detach/close Window A, then fail A's still-open chooser.
                if a_detached {
                    cx.update(|_, cx| {
                        a.update(cx, |viewer, _| viewer.document = None);
                        let _ = win_a.update(cx, |_, window, _| window.remove_window());
                    });
                }
                if let Some(tx) = tx_a_path {
                    tx.send(Err(anyhow::anyhow!("no dialog"))).unwrap();
                }
                if let Some(tx) = tx_a_folder {
                    tx.send(Err(anyhow::anyhow!("no dialog"))).unwrap();
                }
                cx.run_until_parked();

                // 4. A's receipt finished with an error, A's window told of it if open, and B's shared state stayed.
                let receipt_result = cx.update(|_, cx| (wait_a.poll)(cx));
                assert!(
                    matches!(receipt_result, Some(Err(_))),
                    "{case}: receipt={receipt_result:?}"
                );
                cx.read(|cx| {
                    if !a_detached {
                        let viewer = a.read(cx);
                        assert!(!viewer.editor.busy(), "{case}");
                        assert!(viewer.editor.notice.is_some(), "{case}");
                        assert_eq!(viewer.editor.failed, None, "{case}");
                    }
                    let doc = shared.read(cx);
                    assert_eq!(doc.failed_save, kept, "{case}");
                    assert_eq!(doc.unresolved_copy, !b_finishes, "{case}");
                });

                // 5. When B failed, Retry in Window B still belongs to B and opens B's chooser kind.
                if !b_finishes {
                    if b_kind == SaveKind::SaveAs {
                        fs::remove_dir(&common).unwrap();
                    }
                    click_save_status(cx);
                    let asked = (cx.did_prompt_for_new_path(), cx.did_prompt_for_paths());
                    let is_folder = b_kind == SaveKind::NewCopy;
                    assert_eq!(asked, (!is_folder, is_folder), "{case}");
                    if is_folder {
                        cx.simulate_path_prompt_response(|_| None);
                    } else {
                        cx.simulate_new_path_selection(|_| None);
                    }
                    cx.run_until_parked();
                }

                if !a_detached {
                    cx.update(|_, cx| {
                        let _ = win_a.update(cx, |_, window, _| window.remove_window());
                    });
                }
                cx.update(|window, _| window.remove_window());
                let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
                cx.run_until_parked();
            }
        }
    }
    let _ = fs::remove_dir_all(dir);
}

/// The name was free when the chooser gave it, so the system asked nothing. A file that takes it before the app has
/// looked is not replaced: the chooser opens again, and now the system asks about that file.
#[gpui::test]
fn a_file_that_takes_the_chosen_name_before_the_app_looks_is_not_replaced(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::drill::testing as hooks;
    let (dir, view, cx) = editable_tab("save-as-late-file", cx);
    let picked = dir.join("free.pdf");
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            leave_open_edit(viewer, cx);
            viewer.save_as_with_receipt(None, cx);
        })
    });
    cx.run_until_parked();
    let late = picked.clone();
    hooks::on("chooser-closed", move || {
        // chance-ok: the clock of the file system goes in steps, and the file must be newer than the choice
        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::write(&late, b"of another program")
    });
    cx.simulate_new_path_selection(|_| Some(picked.clone()));
    cx.run_until_parked();
    hooks::clear();
    assert!(cx.did_prompt_for_new_path(), "the chooser asks again");
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.editor.last_publish_target, None);
        assert!(viewer.shared().unwrap().read(cx).dirty());
    });
    assert_eq!(fs::read(&picked).unwrap(), b"of another program");
    fs::remove_dir_all(dir).unwrap();
}

/// Two panes choose where a copy goes. The drive of the first choice is slow, so the second one is there before it:
/// then the first writes nothing, says so, and leaves what the second has found.
#[gpui::test]
fn an_older_choice_for_a_copy_never_publishes_after_a_newer_one(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "older-copy");
    let (a, b, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        let (a, b) = (views.a.clone(), views.b.clone());
        (a, b, views.shared.clone(), views.dir.clone())
    });
    cx.update(|_, cx| {
        a.update(cx, |viewer, cx| {
            viewer.save_refused(crate::engine::Error::new("io", "failed"), cx);
        });
        assert!(shared.read(cx).failed_save.unwrap().owner.is_some());
        for view in [&a, &b] {
            let serial = shared.update(cx, |shared, cx| shared.admit_copy(cx));
            assert_eq!(shared.read(cx).failed_save.unwrap().owner, None);
            view.update(cx, |viewer, _| viewer.editor.copy_choice = Some(serial));
        }
        b.update(cx, |viewer, cx| {
            let error = crate::engine::Error::new("io", "failed");
            viewer.save_refused_intent(error, SaveKind::SaveAs, cx);
        });
        let newest = shared.read(cx).failed_save;
        for intent in [
            FailedSave::SaveAs {
                path: dir.join("older.pdf"),
                fact: None,
                content: None,
            },
            FailedSave::NewCopy(dir.join("older.pdf")),
        ] {
            a.update(cx, |viewer, cx| {
                viewer.editor.feedback_key("");
                viewer.publish_with_receipt(intent, None, cx);
                assert_eq!(viewer.editor.last_publish_target, None);
                assert!(viewer.editor.notice.is_some(), "the reader is told");
            });
            assert_eq!(shared.read(cx).failed_save, newest);
        }
        assert!(!shared.read(cx).saving);
    });
    assert!(!dir.join("older.pdf").exists());
    fs::remove_dir_all(dir).unwrap();
}

/// A place for a copy was chosen while the document was busy. Nothing was tried, but the reader still wants it.
#[gpui::test]
fn a_chosen_copy_refused_by_a_busy_document_is_told_and_stays_unresolved(
    cx: &mut gpui::TestAppContext,
) {
    let (views, cx) = linked(cx, "busy-copy");
    let (a, shared, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.shared.clone(), views.dir.clone())
    });
    for is_saving in [true, false] {
        cx.update(|_, cx| {
            shared.update(cx, |shared, cx| {
                shared.clear_save_failure(cx);
                (shared.saving, shared.paging) = (is_saving, !is_saving);
            });
            a.update(cx, |viewer, cx| {
                viewer.editor.feedback_key("");
                let path = dir.join("copy.pdf");
                viewer.publish_with_receipt(
                    FailedSave::SaveAs {
                        path,
                        fact: None,
                        content: None,
                    },
                    None,
                    cx,
                );
                assert!(viewer.editor.notice.is_some());
            });
            shared.update(cx, |shared, _| {
                (shared.saving, shared.paging) = (false, false);
                assert!(shared.unresolved_copy);
                let kind = shared.failed_save.map(|failed| failed.kind);
                assert_eq!(kind, Some(SaveKind::SaveAs));
            });
        });
    }
    assert!(!dir.join("copy.pdf").exists());
    fs::remove_dir_all(dir).unwrap();
}

/// A note commit whose shared admission is refused while sealed must keep the draft open with its
/// text, selection, and local field undo intact, and settle any waiting close as refused; undo and
/// bookmark callers must not mutate UI state when `commit_edits` refuses.
#[gpui::test]
fn refused_note_commit_keeps_draft_and_settles_close_and_callers_stay_clean(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, test_support};
    use crate::viewport::TabEvent;
    use crate::workspace::close::{Changes, Scope};
    use gpui::Focusable as _;
    use std::{cell::RefCell, rc::Rc};

    let (dir, view, cx) = editable_tab("seal-refused-commit", cx);
    let cancelled = Rc::new(RefCell::new(Vec::<Scope>::new()));
    let seen = cancelled.clone();
    cx.update(|_, cx| {
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        cx.subscribe(&view, move |_, event: &TabEvent, _| {
            if let TabEvent::Cancelled(scope) = event {
                seen.borrow_mut().push(*scope);
            }
        })
        .detach();
    });

    // 1. Open a sticky note draft, build local undo history + selection, attach a waiting close,
    // seal editing, and commit the note.
    let field = cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let note = NoteDraft::sticky(0, PAGE, [40., 120.], "#ffd400").unwrap();
            viewer.edit_draft(note, window, cx);
            let field = viewer.editor.active().unwrap().field.clone();
            field.update(cx, |f, cx| {
                f.set_text("First", window, cx);
                f.end_undo_step();
                f.set_text("First second", window, cx);
                f.select_range_for_test(0, 5, window, cx);
            });
            viewer.controls.closing = Some((Scope::Tab, Changes::default()));
            field
        })
    });
    cx.update(|window, cx| {
        test_support::set_state(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        view.update(cx, |viewer, cx| {
            viewer.finish_note(super::FinishNote::Commit, window, cx);
        });
    });
    cx.run_until_parked();

    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.editor.active().is_some(),
            "refused note commit must keep draft open"
        );
        assert_eq!(field.read(cx).text(), "First second");
        assert_eq!(field.read(cx).caret(), (0, 5));
        assert!(
            viewer.controls.closing.is_none(),
            "waiting close must be settled on refusal"
        );
        assert_eq!(
            cancelled.borrow().as_slice(),
            &[Scope::Tab],
            "waiting close must receive refused/cancelled event"
        );
    });

    // Reopen and prove local field undo survived the refused commit.
    cx.update(|window, cx| {
        test_support::set_state(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        window.focus(&field.focus_handle(cx), cx);
        window.dispatch_action(Box::new(crate::field::Undo), cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            field.read(cx).text(),
            "First",
            "local field undo must remain intact after refused commit"
        );
    });

    // 2. Undo caller must not record changed_places / jump view when commit_edits refuses.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.cancel_note(window, cx);
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                .unwrap();
            assert!(viewer.commit_edits(edits, cx));
            viewer.tab.changed_places = None;
        });
        test_support::set_state(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        view.update(cx, |viewer, cx| {
            viewer.history(false, cx);
            assert_eq!(
                viewer.edit_snapshot().unwrap().1.live().count(),
                1,
                "refused undo must keep annotation"
            );
            assert!(
                viewer.tab.changed_places.is_none(),
                "refused undo must not schedule view jump"
            );
        });
    });

    // 3. Bookmark outline caller must return false without mutating outline selection on refusal.
    cx.update(|_, cx| {
        test_support::set_state(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let mut next = edits.metadata().clone();
            next.bookmarks = Some(Vec::new());
            edits.set_metadata(next).unwrap();
            assert!(viewer.commit_edits(edits, cx));
        });
        test_support::set_state(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let mut next = edits.metadata().clone();
            next.bookmarks = Some(vec![serde_json::json!({
                "title": "Blocked",
                "pageNumber": 1,
                "items": []
            })]);
            edits.set_metadata(next).unwrap();
            assert!(!viewer.commit_edits(edits, cx));
            assert!(
                viewer
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .metadata()
                    .bookmarks
                    .as_ref()
                    .unwrap()
                    .is_empty(),
                "refused bookmark commit must leave bookmarks empty"
            );
        });
    });

    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn editing_one_card_preserves_sibling_order_and_linked_tab_text(cx: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler as _;

    let (views, cx) = linked(cx, "editing-sibling-cards");
    let (a, b, dir) = cx.read(|cx| {
        let views = views.read(cx);
        (views.a.clone(), views.b.clone(), views.dir.clone())
    });
    cx.update(|window, cx| {
        b.update(cx, |v, cx| v.edit_draft(sticky("other tab"), window, cx));
        a.update(cx, |v, cx| {
            for text in ["first", "second", "third"] {
                v.edit_draft(sticky(text), window, cx);
            }
            let field = v.editor.active().unwrap().field.clone();
            field.update(cx, |f, cx| {
                f.replace_text_in_range(Some(0..5), "edited", window, cx)
            });
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let shared = views.read(cx).shared.read(cx);
        let texts = |tab: &str| {
            shared
                .notes_for(tab)
                .into_iter()
                .map(|n| n.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(texts(&a.read(cx).tab.id), ["first", "second", "edited"]);
        assert_eq!(texts(&b.read(cx).tab.id), ["other tab"]);
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn sibling_cards_survive_commit_save_and_exhausted_local_undo(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("sibling-cards", cx);
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |v, cx| {
            v.open_draft(
                NoteDraft::sticky(0, PAGE, [40., 620.], "#ffd400"),
                window,
                cx,
            );
        });
    });
    cx.simulate_input("Erste");
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            let mut stale = v.editor.note_draft(cx).unwrap();
            let field = v.editor.active().unwrap().id();
            stale.text.clear();
            v.editor.restore_note(stale, cx);
            assert_eq!(v.editor.cards.len(), 1);
            assert_eq!(v.editor.active().unwrap().id(), field);
            assert_eq!(v.editor.note_draft(cx).unwrap().text, "Erste");
            v.open_draft(
                NoteDraft::sticky(0, PAGE, [400., 300.], "#ffd400"),
                window,
                cx,
            );
        })
    });
    cx.simulate_input("Вторая");
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            let shared = v.shared().unwrap().clone();
            assert_eq!(shared.read(cx).notes_for(&v.tab.id).len(), 2);
            v.escape_note(window, cx);
            let pending = shared.read(cx).notes_for(&v.tab.id);
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].text, "Erste");
            v.edit_draft(pending[0].clone(), window, cx);
            let second = v
                .edit_snapshot()
                .unwrap()
                .1
                .live()
                .next()
                .and_then(NoteDraft::editing)
                .unwrap();
            v.edit_draft(second, window, cx);
        })
    });
    cx.simulate_input("!");
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        })
    });
    cx.run_until_parked();
    for _ in 0..3 {
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        });
    }
    cx.read(|cx| {
        let v = view.read(cx);
        let notes: Vec<_> = v.editor.snapshots(cx).map(|n| n.text).collect();
        assert_eq!(notes, ["Erste", "Вторая"]);
        let edits = v.edit_snapshot().unwrap().1;
        assert_eq!(edits.live().count(), 2);
        assert!(edits.live().any(|e| e.fields["contents"] == "Вторая!"));
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn sibling_cards_shortcuts_target_focused_card(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable as _;
    for key in [
        "escape",
        if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        },
    ] {
        let (dir, view, cx) = editable_tab(key, cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |v, cx| {
                v.open_draft(Ok(sticky("A")), window, cx);
            });
        });
        cx.run_until_parked();
        let field = cx.read(|cx| view.read(cx).editor.cards.first().unwrap().field.clone());
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let mut b = NoteDraft::new(0, PAGE, [20., 80., 200., 120.], 22.).unwrap();
                b.text = "unfinished".into();
                v.open_draft(Ok(b), window, cx);
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.focus(&field.focus_handle(cx), cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let v = view.read(cx);
            let drafts = v.shared().unwrap().read(cx).notes_for(&v.tab.id);
            assert_eq!(drafts.last().unwrap().text, "A", "recovery focus");
        });
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        cx.read(|cx| {
            let v = view.read(cx);
            assert_eq!(
                v.editor.snapshots(cx).map(|n| n.text).collect::<Vec<_>>(),
                ["unfinished"],
                "{key}"
            );
            assert!(
                v.edit_snapshot()
                    .unwrap()
                    .1
                    .live()
                    .any(|e| e.fields["contents"] == "A")
            );
        });
        let _ = fs::remove_dir_all(dir);
    }
}

#[gpui::test]
fn sibling_cards_composition_blocks_save_visibly(cx: &mut gpui::TestAppContext) {
    use gpui::{EntityInputHandler as _, Focusable as _};
    let (dir, view, cx) = editable_tab("card-ime", cx);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_draft(Ok(sticky("A")), window, cx);
            let field = v.editor.cards.first().unwrap().field.clone();
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx)
            });
            v.open_draft(Ok(sticky("B")), window, cx);
            v.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
            assert_eq!(
                v.editor.feedback_state().map(|n| n.key()),
                Some("errors.annotation.finishNote")
            );
            assert!(field.focus_handle(cx).is_focused(window));
            assert!(field.read(cx).entry().is_none());
            assert_eq!(v.editor.last_publish_target, None);
        })
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn sibling_cards_refuse_publish_from_other_view(cx: &mut gpui::TestAppContext) {
    let (views, cx) = linked(cx, "cards-other-view");
    cx.update(|window, cx| {
        let views = views.read(cx);
        let (a, b) = (views.a.clone(), views.b.clone());
        a.update(cx, |v, cx| v.edit_draft(sticky("unfinished"), window, cx));
        b.update(cx, |v, cx| {
            let _wait = v.agent_save(&Default::default(), window, cx);
            assert_eq!(
                v.editor.feedback_state().map(|n| n.key()),
                Some("errors.annotation.finishNote")
            );
            assert_eq!(v.editor.last_publish_target, None);
        });
    });
}

#[gpui::test]
fn sibling_cards_missing_page_focuses_blocker(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("card-missing-page", cx);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            let mut note = NoteDraft::sticky(99, PAGE, [30., 150.], "#ffd400").unwrap();
            note.text = "off page".into();
            v.open_draft(Ok(note), window, cx);
            let focus = v.editor.draft_focus(cx).unwrap();
            v.open_draft(Ok(sticky("B")), window, cx);
            v.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
            assert_eq!(
                v.editor.feedback_state().map(|n| n.key()),
                Some("errors.annotation.notePageUnavailable")
            );
            assert!(focus.is_focused(window));
            assert_eq!(v.editor.note_draft(cx).unwrap().text, "off page");
            assert_eq!(v.editor.last_publish_target, None);
        })
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn rejected_assistant_update_leaves_open_cards_out_of_history(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("cards-refused", cx);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_draft(Ok(sticky("A")), window, cx);
            v.open_draft(Ok(sticky("B")), window, cx);
            let before = v.unsaved_notes(cx);
            assert_eq!(before.len(), 2);
            let request = serde_json::json!({"id":"missing","text":"changed"});
            assert!(
                v.agent_action(
                    "annotation.update_note",
                    request.as_object().unwrap(),
                    false,
                    window,
                    cx
                )
                .is_err()
            );
            assert_eq!(v.edit_snapshot().unwrap().1.live().count(), 0);
            assert!(v.unsaved_notes(cx) == before);
        })
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn composing_card_stays_with_its_view(cx: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler as _;
    let (views, cx) = linked(cx, "card-ime-transfer");
    let (a, b, dir) = cx.read(|cx| {
        let v = views.read(cx);
        (v.a.clone(), v.b.clone(), v.dir.clone())
    });
    let note = sticky("before");
    let field = cx.update(|window, cx| {
        a.update(cx, |v, cx| {
            v.edit_draft(note.clone(), window, cx);
            v.editor.cards.first().unwrap().field.clone()
        })
    });
    cx.update(|window, cx| {
        field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx)
        })
    });
    cx.update(|window, cx| b.update(cx, |v, cx| v.edit_draft(note, window, cx)));
    cx.read(|cx| {
        assert!(b.read(cx).editor.cards.is_empty());
        assert!(a.read(cx).editor.cards.first().unwrap().field == field);
        assert!(field.read(cx).is_composing());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn transfer_seed_refuses_a_marked_second_card(cx: &mut gpui::TestAppContext) {
    use gpui::{EntityInputHandler as _, Focusable as _};
    let (dir, view, cx) = editable_tab("transfer-marked", cx);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.edit_draft(sticky("first"), window, cx);
            v.edit_draft(sticky("second"), window, cx);
            let field = v.editor.cards[1].field.clone();
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx)
            });
            assert!(v.snapshot(cx).is_none());
            assert!(v.composing_card(cx).unwrap().is_focused(window));
            assert!(field.focus_handle(cx).is_focused(window));
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, "日本", window, cx)
            });
            assert!(!field.read(cx).is_composing());
            let seed = v.snapshot(cx).unwrap();
            assert_eq!(seed.notes.len(), 2);
            assert_eq!(seed.notes[0].text, "first");
            assert!(seed.notes[1].text.contains("日本"));
            assert!(!seed.notes[1].text.contains("に"));
        })
    });
    let _ = fs::remove_dir_all(dir);
}

fn focus_sticky_beside_label<'a>(
    name: &str,
    cx: &'a mut gpui::TestAppContext,
) -> (
    std::path::PathBuf,
    gpui::Entity<Viewer>,
    &'a mut gpui::VisualTestContext,
) {
    use crate::viewport::{Zoom, tab::Panel};
    use gpui::{Modifiers, px, size};

    let (dir, view, cx) = editable_tab(name, cx);
    cx.simulate_resize(size(px(1400.), px(1050.)));
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |v, cx| {
            v.toggle_sidebar(window, cx);
            v.show_sidebar_panel(Panel::Annotations, window, cx);
            v.zoom_to(Zoom::Manual(1.), v.centre());
            v.jump(1);
            v.open_draft(Ok(sticky("Yellow")), window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_draft(
                NoteDraft::new(0, PAGE, [80., 590., 300., 630.], 22.),
                window,
                cx,
            );
        });
    });
    cx.simulate_input("Black");
    cx.run_until_parked();
    let card = cx.debug_bounds("note-window").unwrap();
    cx.simulate_click(card.center(), Modifiers::none());
    cx.run_until_parked();
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.note_draft(cx).unwrap().text, "Yellow");
        assert!(v.editor.label_draft().is_some());
    });
    (dir, view, cx)
}

#[gpui::test]
fn dragging_an_inline_box_while_a_sticky_has_focus_keeps_the_drop(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let (dir, _view, cx) = focus_sticky_beside_label("sticky-label-drop", cx);
    let card = cx.debug_bounds("note-window").unwrap();
    let before = cx.debug_bounds("label-editor").unwrap();
    let from = cx.debug_bounds("label-move").unwrap().center();
    let to = from + point(px(45.), px(30.));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let preview = cx.debug_bounds("label-editor").unwrap();
    assert!(preview.left() > before.left() + px(40.));
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("label-editor").unwrap(), preview);
    let from = preview.bottom_right();
    let to = from + point(px(42.), px(12.));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let larger = cx.debug_bounds("label-editor").unwrap();
    assert!(larger.size.width > preview.size.width);
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("label-editor").unwrap(), larger);
    assert_eq!(cx.debug_bounds("note-window").unwrap(), card);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn properties_follow_focus_between_a_sticky_and_inline_box(cx: &mut gpui::TestAppContext) {
    use gpui::Modifiers;
    let (dir, view, cx) = focus_sticky_beside_label("sticky-label-style", cx);
    let color = |cx: &gpui::App| view.read(cx).current_color(cx).unwrap().to_owned();
    assert_eq!(cx.read(color), "#ffd400");
    assert!(cx.debug_bounds("annotation-text-resize-hint").is_none());
    let swatch = cx.debug_bounds("panel-swatch-sixth").unwrap();
    cx.simulate_click(swatch.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.read(color), super::SWATCHES[5]);
    let label = cx.debug_bounds("label-editor").unwrap();
    cx.simulate_click(label.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.read(color), "#111827");
    assert!(cx.debug_bounds("annotation-text-resize-hint").is_some());
    let swatch = cx.debug_bounds("panel-swatch-sixth").unwrap();
    cx.simulate_click(swatch.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.read(color), super::SWATCHES[5]);
    assert_eq!(
        cx.read(|cx| view.read(cx).note_draft(cx).unwrap().text),
        "Black"
    );
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn refusing_a_background_label_keeps_the_keyboard_and_inspector_on_the_sticky(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = focus_sticky_beside_label("background-label", cx);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            assert!(v.editor.draft_focus(cx).unwrap().is_focused(window));
            v.keep_note_open_then(window, cx, |_, _, _| panic!("a stale save continued"));
            assert!(v.editor.busy());
            // Even with an engine beside this test, a newer edit refuses the command.
            let (_, mut edits) = v.edit_snapshot().unwrap();
            edits
                .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                .unwrap();
            assert!(v.commit_edits(edits, cx));
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            assert!(!v.editor.busy());
            assert!(v.editor.feedback_state().is_some());
            assert!(v.editor.draft_focus(cx).unwrap().is_focused(window));
            assert_eq!(v.note_draft(cx).unwrap().text, "Yellow");
            assert!(v.pick_color("#ef4444", cx));
            assert_eq!(v.current_color(cx), Some("#ef4444"));
            assert_eq!(
                v.editor
                    .label_draft()
                    .unwrap()
                    .label_field("color")
                    .unwrap(),
                "#111827"
            );
        });
    });
    assert!(cx.debug_bounds("annotation-text-resize-hint").is_none());
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn save_as_on_a_slow_delivering_drive_shows_busy_after_chooser_and_is_not_refused(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::{drill::testing as hooks, reach::drills};
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document::SharedDocument, session::Session};
    use gpui::AppContext as _;

    hooks::let_time_pass();
    let dir = crate::store::testing::scratch("slow-delivering-choice");
    let source = dir.join("sample.pdf");
    let original = crate::whiteboard::build_blank_pdf(4);
    fs::write(&source, &original).unwrap();
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .optimize_pdf_on_save_as = false;
    });

    let target = dir.join("Target.pdf");
    fs::write(
        &target,
        b"%PDF-1.4\n% existing target on slow drive\n%%EOF\n",
    )
    .unwrap();
    let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits.import(vec![], &revision).unwrap();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let shared =
            cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx));
        let view = cx.new(|cx| {
            let mut viewer = test_tab("slow-delivering-choice", shared, &grant, window, cx);
            viewer.document.as_mut().unwrap().revision = revision.clone().into();
            viewer
        });
        crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
    });
    let view = cx.update(|_, cx| host.read(cx).viewer());
    cx.refresh().unwrap();
    cx.run_until_parked();
    let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

    let other_dead = dir.join("other-drive.pdf");
    // Sets reach's test silence limit to 1500 ms while `target` itself keeps delivering pieces.
    let short = drills::Dead::new(&other_dead);
    let slow_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slow_flag = std::sync::Arc::clone(&slow_ran);
    hooks::on("whole-read", move || {
        if !slow_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
            // chance-ok: hold whole-read past reach's 1500 ms test limit to verify delivering drives are not timed out
            std::thread::sleep(std::time::Duration::from_millis(1800));
        }
        Ok(())
    });

    let (tx, rx) = futures::channel::oneshot::channel();
    let (release_choice, wait_choice) = futures::channel::oneshot::channel();
    super::CHOICE_GATE.with(|cell| *cell.borrow_mut() = Some(wait_choice));
    let (receipt, mut wait) = SaveReceipt::new("save-as unfinished");
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.pick_save_as_from(rx, None, Some(receipt), cx);
            assert_eq!(v.editor.busy, Some(BusyKind::Picker));
            assert!(!v.raw_busy_or_saving(cx));
        });
    });
    tx.send(Ok(Some(target.clone()))).unwrap();
    cx.run_until_parked();

    // Immediately after the chooser closes, before `look_at_choice` finishes, the saving busy state is active.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            assert_eq!(v.editor.busy, Some(BusyKind::Saving));
            assert!(v.raw_busy_or_saving(cx));
            assert!(v.tab_busy_active(cx));
            assert!(v.focus_state(window, cx).saving);
            v.force_busy_elapsed_for_test(std::time::Duration::from_secs(1));
            assert!(v.visual_busy_shown(cx));
            assert!(v.visual_focus_state(window, cx).saving);
        });
    });

    release_choice.send(()).unwrap();
    cx.run_until_parked();
    hooks::clear();
    short.answer();
    drills::next_start(&other_dead);
    assert!(slow_ran.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        matches!(cx.update(|_, cx| (wait.poll)(cx)), Some(Ok(_))),
        "slow drive that still delivers must not refuse Save As choice"
    );
    assert_eq!(fs::read(&target).unwrap(), original);
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    let _ = fs::remove_dir_all(dir);
}

/// Rewrites `path` in place with `bytes` of the same length and restores its modification time,
/// leaving `path_fact` unchanged while advancing change time.
fn rewrite_in_place_restoring_mtime(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let modified = fs::metadata(path)?.modified()?;
    let fact = crate::store::witness::path_fact(path)?;
    let mut file = fs::OpenOptions::new().write(true).open(path)?;
    file.write_all(bytes)?;
    file.flush()?;
    file.set_modified(modified)?;
    drop(file);
    assert_eq!(crate::store::witness::path_fact(path)?, fact);
    Ok(())
}

/// S1: Another program rewrites the chosen target in place with restored mtime and length during
/// the choice lookup (after initial approval, before steady read). Save As must conflict, keep the
/// rewritten bytes intact, and reopen the chooser.
#[gpui::test]
fn save_as_conflicts_when_target_rewritten_during_lookup_before_read(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::drill::testing as hooks;
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document::SharedDocument, session::Session};
    use gpui::AppContext as _;

    hooks::let_time_pass();
    let dir = crate::store::testing::scratch("save-as-s1-lookup-rewrite");
    let source = dir.join("sample.pdf");
    let copy = dir.join("copy.pdf");
    let original = crate::whiteboard::build_blank_pdf(2);
    fs::write(&source, &original).unwrap();
    fs::write(&copy, b"approved").unwrap();
    let has_ctime = crate::store::witness::approval(&copy)
        .unwrap()
        .as_deref()
        .is_some_and(|v| crate::store::witness::proves_unchanged(v, v));
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .optimize_pdf_on_save_as = false;
    });
    let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let shared =
            cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx));
        let view = cx.new(|cx| {
            let mut viewer = test_tab("save-as-s1-lookup-rewrite", shared, &grant, window, cx);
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
    let mut done = false;
    hooks::on("save-as-choice-looked", move || {
        if !std::mem::replace(&mut done, true) {
            rewrite_in_place_restoring_mtime(&target, b"other's!")?;
            hooks::sync_file(crate::store::witness::path_stat(&target)?.unwrap());
        }
        Ok(())
    });
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| Some(copy.clone()));
    cx.run_until_parked();
    hooks::clear();

    assert_eq!(fs::read(&copy).unwrap(), b"other's!");
    if has_ctime {
        assert!(
            cx.did_prompt_for_new_path(),
            "conflict during lookup must reopen the Save As chooser"
        );
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
    } else {
        assert!(
            !cx.did_prompt_for_new_path(),
            "unchanged file fact without ctime ends with the conflict error, as on main"
        );
    }
    cx.read(|cx| {
        let shared = view.read(cx).shared().unwrap().read(cx);
        assert_eq!(shared.failed_save.map(|f| f.kind), Some(SaveKind::SaveAs));
    });
    assert_eq!(fs::read(&copy).unwrap(), b"other's!");
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    let _ = fs::remove_dir_all(dir);
}

/// S2: After a steady choice finishes, another program rewrites the target in place with different
/// bytes while restoring mtime and length (advancing ctime). Publication conflicts and the follow-up
/// must reopen the Save As chooser for both lasting and fresh targets.
#[gpui::test]
fn save_as_reopens_chooser_after_in_place_rewrite_with_restored_mtime(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::drill::testing as hooks;
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document::SharedDocument, session::Session};
    use gpui::AppContext as _;

    let dir = crate::store::testing::scratch("save-as-s2-reopen-chooser");
    let source = dir.join("sample.pdf");
    let original = crate::whiteboard::build_blank_pdf(2);
    fs::write(&source, &original).unwrap();
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .optimize_pdf_on_save_as = false;
    });
    for is_older in [true, false] {
        hooks::clear();
        if is_older {
            hooks::let_time_pass();
        }
        let copy = dir.join(format!("copy-{is_older}.pdf"));
        fs::write(&copy, b"approved").unwrap();
        let has_ctime = crate::store::witness::approval(&copy)
            .unwrap()
            .as_deref()
            .is_some_and(|v| crate::store::witness::proves_unchanged(v, v));
        let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
        let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let shared =
                cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx));
            let view = cx.new(|cx| {
                let mut viewer = test_tab("save-as-s2", shared, &grant, window, cx);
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
        let mut done = false;
        hooks::on("s3-reserved", move || {
            if !std::mem::replace(&mut done, true) {
                rewrite_in_place_restoring_mtime(&target, b"other's!")?;
                hooks::stop_clock();
            }
            Ok(())
        });
        let compared = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let compared_flag = compared.clone();
        hooks::on("save-as-compared", move || {
            compared_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            hooks::take_read();
            Ok(())
        });
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(copy.clone()));
        cx.run_until_parked();
        let follow_up_read = hooks::take_read();
        hooks::clear();

        assert_eq!(fs::read(&copy).unwrap(), b"other's!", "is_older={is_older}");
        assert!(compared.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            follow_up_read, 0,
            "T2: conflict follow-up must check initial approval by metadata alone (is_older={is_older})"
        );
        if has_ctime {
            assert!(
                cx.did_prompt_for_new_path(),
                "in-place rewrite with restored mtime must reopen chooser (is_older={is_older})"
            );
            cx.simulate_new_path_selection(|_| None);
            cx.run_until_parked();
        } else {
            assert!(
                !cx.did_prompt_for_new_path(),
                "unchanged file fact without ctime ends without reprompting (is_older={is_older})"
            );
        }
        let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

/// T2 (drive without ctime): when `choice` fell back to a direct `file_witness` with content,
/// rewriting different bytes under unchanged metadata conflicts at publication and the follow-up
/// checks metadata only without reprompting in a loop or reading the file again.
#[gpui::test]
fn save_as_conflict_on_no_ctime_drive_does_not_reprompt_when_fact_matches(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::drill::testing as hooks;
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document::SharedDocument, session::Session};
    use gpui::AppContext as _;

    let dir = crate::store::testing::scratch("save-as-t2-no-ctime");
    let source = dir.join("sample.pdf");
    let copy = dir.join("copy.pdf");
    let original = crate::whiteboard::build_blank_pdf(2);
    fs::write(&source, &original).unwrap();
    fs::write(&copy, b"approved").unwrap();
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .optimize_pdf_on_save_as = false;
    });
    let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let shared =
            cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx));
        let view = cx.new(|cx| {
            let mut viewer = test_tab("save-as-t2-no-ctime", shared, &grant, window, cx);
            viewer.document.as_mut().unwrap().revision = revision.clone().into();
            viewer
        });
        crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
    });
    let view = cx.update(|_, cx| host.read(cx).viewer());
    cx.refresh().unwrap();
    cx.run_until_parked();
    let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

    hooks::on("change-time", || {
        Err(std::io::Error::other(crate::store::drill::Forced))
    });
    let target = copy.clone();
    let mut done = false;
    hooks::on("s3-reserved", move || {
        if !std::mem::replace(&mut done, true) {
            rewrite_in_place_restoring_mtime(&target, b"other's!")?;
        }
        Ok(())
    });
    hooks::on("save-as-compared", || {
        hooks::take_read();
        Ok(())
    });
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.save_as_with_receipt(None, cx)));
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| Some(copy.clone()));
    cx.run_until_parked();
    let follow_up_read = hooks::take_read();
    hooks::clear();

    assert_eq!(fs::read(&copy).unwrap(), b"other's!");
    assert_eq!(
        follow_up_read, 0,
        "follow-up on a direct content witness must stay metadata-only"
    );
    assert!(
        !cx.did_prompt_for_new_path(),
        "unchanged file fact on a drive without ctime must end with the conflict error, as on main"
    );
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    let _ = fs::remove_dir_all(dir);
}

/// T1 end-to-end: after `look_at_choice` completes its steady read, another program atomically
/// replaces the chosen target with a separately created file of identical bytes (new inode) before
/// `approve`. Save As must conflict, keep the replacement intact, and reopen the chooser.
#[gpui::test]
fn save_as_reopens_chooser_when_replaced_by_new_inode_with_identical_bytes(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::drill::testing as hooks;
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document::SharedDocument, session::Session};
    use gpui::AppContext as _;

    hooks::let_time_pass();
    let dir = crate::store::testing::scratch("save-as-t1-identical-bytes");
    let source = dir.join("sample.pdf");
    let copy = dir.join("copy.pdf");
    let original = crate::whiteboard::build_blank_pdf(2);
    fs::write(&source, &original).unwrap();
    fs::write(&copy, b"approved").unwrap();
    let has_lasting = crate::store::witness::Seen::at_path(&copy)
        .unwrap()
        .and_then(crate::store::witness::Seen::lasting)
        .is_some();
    if !has_lasting {
        hooks::clear();
        let _ = fs::remove_dir_all(dir);
        return;
    }
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .optimize_pdf_on_save_as = false;
    });
    let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let shared =
            cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx));
        let view = cx.new(|cx| {
            let mut viewer = test_tab("save-as-t1", shared, &grant, window, cx);
            viewer.document.as_mut().unwrap().revision = revision.clone().into();
            viewer
        });
        crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
    });
    let view = cx.update(|_, cx| host.read(cx).viewer());
    cx.refresh().unwrap();
    cx.run_until_parked();
    let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());

    let (fact, seen) = crate::store::witness::choice(&copy)
        .unwrap()
        .map_or((None, None), |(f, s)| (Some(f), s));
    let content = seen.and_then(|s| crate::store::witness::steady_content(&copy, &s));
    assert!(
        content.is_some(),
        "steady read on older local target must succeed: {content:?}"
    );
    let replacement = dir.join("copy.new.pdf");
    fs::write(&replacement, b"approved").unwrap();
    let new_ino = crate::store::witness::path_stat(&replacement)
        .unwrap()
        .unwrap()
        .ino;
    fs::rename(&replacement, &copy).unwrap();

    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.publish_with_receipt(
                FailedSave::SaveAs {
                    path: copy.clone(),
                    fact,
                    content,
                },
                None,
                cx,
            );
        });
    });
    cx.run_until_parked();
    hooks::clear();

    assert_eq!(
        crate::store::witness::path_stat(&copy)
            .unwrap()
            .unwrap()
            .ino,
        new_ino,
        "new file identity with identical bytes must stay untouched"
    );
    assert_eq!(fs::read(&copy).unwrap(), b"approved");
    assert!(
        cx.did_prompt_for_new_path(),
        "replacing target with a different inode of identical bytes must conflict and reopen chooser"
    );
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    let _ = fs::remove_dir_all(dir);
}

/// F1: A target whose change time was recent at choice is rewritten in place within the same clock
/// tick (restoring length and mtime) before `steady_content`, while perceived time advances past
/// 2 s before the read, then only the change time moves before approval. Save As must conflict,
/// keep the rewritten file intact, and reopen the chooser.
#[gpui::test]
fn save_as_conflicts_and_reopens_chooser_when_recent_choice_ages_after_same_tick_rewrite(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::drill::testing as hooks;
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::{document::SharedDocument, session::Session};
    use gpui::AppContext as _;

    let dir = crate::store::testing::scratch("save-as-f1-aged-recent-choice");
    let source = dir.join("sample.pdf");
    let copy = dir.join("copy.pdf");
    let original = crate::whiteboard::build_blank_pdf(2);
    fs::write(&source, &original).unwrap();
    fs::write(&copy, b"approved").unwrap();
    let now_ns = i128::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap();
    hooks::hold_clock(now_ns);
    let has_ctime = crate::store::witness::approval(&copy)
        .unwrap()
        .as_deref()
        .is_some_and(|v| crate::store::witness::proves_unchanged(v, v));
    if !has_ctime {
        hooks::clear();
        let _ = fs::remove_dir_all(dir);
        return;
    }

    let revision = crate::engine::file_revision(&source).unwrap();
    let store = crate::store::Store::open(&dir.join("store")).unwrap();
    install(cx, None, Some(store.clone()));
    cx.update(crate::field::install);
    cx.update(|cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .optimize_pdf_on_save_as = false;
    });
    let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let shared =
            cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx));
        let view = cx.new(|cx| {
            let mut viewer = test_tab("save-as-f1", shared, &grant, window, cx);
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
    let looked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let looked_flag = looked.clone();
    hooks::on("save-as-choice-looked", move || {
        if !looked_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
            rewrite_in_place_restoring_mtime(&target, b"other's!")?;
            hooks::let_time_pass();
        }
        Ok(())
    });

    let edits = cx.read(|cx| view.read(cx).shared().unwrap().read(cx).edits.clone());
    let intent = super::look_at_choice(copy.clone(), None, edits, std::time::SystemTime::now())
        .unwrap()
        .unwrap();
    assert!(
        looked.load(std::sync::atomic::Ordering::SeqCst),
        "save-as-choice-looked must have fired"
    );
    hooks::hold_clock(now_ns + 1);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.publish_with_receipt(intent, None, cx)
        })
    });
    cx.run_until_parked();
    hooks::clear();

    assert_eq!(fs::read(&copy).unwrap(), b"other's!");
    assert!(
        cx.did_prompt_for_new_path(),
        "F1: recent choice that aged before steady_content must conflict and reopen chooser"
    );
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    let _ = fs::remove_dir_all(dir);
}

fn edited_picture_tab<'a>(
    case: &str,
    image_name: &str,
    image_bytes: &[u8],
    cx: &'a mut gpui::TestAppContext,
) -> (
    std::path::PathBuf,
    std::path::PathBuf,
    Vec<u8>,
    gpui::Entity<Viewer>,
    &'a mut gpui::VisualTestContext,
) {
    use crate::history::pages::PageMap;
    use crate::store::Store;
    use crate::viewport::tab::tests::{install, test_tab};
    use crate::workspace::document::SharedDocument;
    use gpui::AppContext as _;

    let dir = crate::store::testing::scratch(case);
    let dir = crate::store::fsio::resolve_destination(&dir).unwrap();
    let store = Store::open(&dir.join("store")).unwrap();
    let picture = dir.join(image_name);
    fs::write(&picture, image_bytes).unwrap();
    let blank = crate::whiteboard::build_blank_pdf(1);
    let converted = dir.join("converted.pdf");
    fs::write(&converted, &blank).unwrap();

    let mut edits = PilotEdit::viewed_picture(&store, &picture, &converted).unwrap();
    let working = edits.working().unwrap().path.clone();
    let revision = crate::engine::file_revision(&working).unwrap();
    edits.import(Vec::new(), &revision).unwrap();
    edits.apply_pages_for_test(PageMap::touch(1, &[0]).unwrap(), Vec::new());
    let grant = crate::application::grant::Grant::acquire(working).unwrap();
    let name = dir.join(format!(
        "{}.pdf",
        picture.file_stem().unwrap().to_string_lossy()
    ));

    install(cx, None, Some(store));
    cx.update(crate::field::install);
    cx.update(|cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .optimize_pdf_on_save_as = false;
    });
    let (host, cx) = cx.add_window_view(|window, cx| {
        let shared = cx.new(|cx| SharedDocument::new(name, revision.clone(), Some(edits), cx));
        let viewer = cx.new(|cx| {
            let mut viewer = test_tab(case, shared, &grant, window, cx);
            viewer.document.as_mut().unwrap().revision = revision.into();
            viewer
        });
        crate::viewport::chrome::ChromeViewerHost::new(viewer, window, cx)
    });
    let view = cx.update(|_, cx| host.read(cx).viewer());
    cx.refresh().unwrap();
    cx.run_until_parked();
    (dir, picture, blank, view, cx)
}

#[gpui::test]
fn edited_picture_ctrl_s_opens_save_dialog_and_binds_new_pdf(cx: &mut gpui::TestAppContext) {
    let png = b"\x89PNG\r\n\x1a\npng-picture-bytes";
    let (dir, picture, edited, view, cx) =
        edited_picture_tab("picture-ctrl-s", "photo.png", png, cx);
    let saved = dir.join("photo.pdf");
    let gate = cx.update(|_, cx| {
        cx.global::<crate::workspace::session::Session>()
            .readers
            .push_open_gate()
    });
    cx.read(|cx| {
        let shared = view.read(cx).shared().unwrap().read(cx);
        assert!(shared.requires_save_as && shared.dirty());
        assert_eq!(shared.save_as_name().as_deref(), Some("photo.pdf"));
        assert_eq!(crate::output::folder(&shared.destination()), dir);
    });

    // Ctrl+S opens the Save dialog; Cancel leaves edits intact with no red error.
    view.update_in(cx, |viewer, window, cx| {
        viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|proposed| {
        assert_eq!(proposed, dir);
        None
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let shared = viewer.shared().unwrap().read(cx);
        assert!(shared.dirty() && shared.requires_save_as && !shared.save_failed());
        assert!(viewer.editor.feedback_state().is_none());
    });
    assert!(!saved.exists());

    // Saving binds the tab to photo.pdf so the next Ctrl+S saves directly without a dialog.
    view.update_in(cx, |viewer, window, cx| {
        viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|proposed| {
        assert_eq!(proposed, dir);
        Some(saved.clone())
    });
    cx.run_until_parked();
    assert_eq!(fs::read(&saved).unwrap(), edited);
    cx.read(|cx| {
        let shared = view.read(cx).shared().unwrap().read(cx);
        assert!(!shared.dirty() && !shared.requires_save_as);
        assert_eq!(shared.destination(), saved);
    });

    view.update_in(cx, |viewer, window, cx| {
        let (_, mut edits) = viewer.edit_snapshot().unwrap();
        edits.set_fake_publish_for_test();
        edits
            .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
            .unwrap();
        assert!(viewer.commit_edits(edits, cx));
        viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
    });
    cx.run_until_parked();
    assert!(!cx.did_prompt_for_new_path());
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.editor.last_publish_target, Some(None));
        assert!(!viewer.shared().unwrap().read(cx).dirty());
    });
    assert_eq!(fs::read(&picture).unwrap(), png);
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn edited_picture_toolbar_save_opens_save_dialog_and_binds_new_pdf(cx: &mut gpui::TestAppContext) {
    let jpg = b"\xff\xd8\xff\xe0jpeg-picture-bytes";
    let (dir, picture, edited, view, cx) =
        edited_picture_tab("picture-toolbar-save", "shot.jpg", jpg, cx);
    let saved = dir.join("shot.pdf");
    let gate = cx.update(|_, cx| {
        cx.global::<crate::workspace::session::Session>()
            .readers
            .push_open_gate()
    });

    view.update_in(cx, |viewer, window, cx| {
        let (focus, _, _) = viewer.menu_focus(window, cx);
        assert!(Action::Reader(Command::Save).state(focus).enabled);
        viewer.run_action(Action::Reader(Command::Save), Origin::Toolbar, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|proposed| {
        assert_eq!(proposed, dir);
        None
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let shared = viewer.shared().unwrap().read(cx);
        assert!(shared.dirty() && shared.requires_save_as && !shared.save_failed());
        assert!(viewer.editor.feedback_state().is_none());
    });

    view.update_in(cx, |viewer, window, cx| {
        viewer.run_action(Action::Reader(Command::Save), Origin::Toolbar, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| Some(saved.clone()));
    cx.run_until_parked();
    assert_eq!(fs::read(&saved).unwrap(), edited);
    cx.read(|cx| {
        let shared = view.read(cx).shared().unwrap().read(cx);
        assert!(!shared.dirty() && !shared.requires_save_as);
        assert_eq!(shared.destination(), saved);
    });
    assert_eq!(fs::read(&picture).unwrap(), jpg);
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn edited_picture_bytes_stay_unchanged_across_formats_and_saves(cx: &mut gpui::TestAppContext) {
    for (case, file_name, bytes, pdf_name) in [
        (
            "pic-bytes-png",
            "photo.png",
            b"\x89PNG\r\n\x1a\npng-data".as_slice(),
            "photo.pdf",
        ),
        (
            "pic-bytes-jpg",
            "shot.jpg",
            b"\xff\xd8\xff\xe0jpg-data".as_slice(),
            "shot.pdf",
        ),
        (
            "pic-bytes-tiff",
            "scan.tiff",
            b"II*\x00tiff-data".as_slice(),
            "scan.pdf",
        ),
    ] {
        let (dir, picture, edited, view, cx) = edited_picture_tab(case, file_name, bytes, cx);
        let saved = dir.join(pdf_name);
        let gate = cx.update(|_, cx| {
            cx.global::<crate::workspace::session::Session>()
                .readers
                .push_open_gate()
        });

        // Cancel Save dialog.
        view.update_in(cx, |viewer, window, cx| {
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path(), "{case}");
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        assert_eq!(fs::read(&picture).unwrap(), bytes, "{case}: cancel");

        // Trying to pick the original picture itself is refused without touching its bytes.
        view.update_in(cx, |viewer, window, cx| {
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path(), "{case}");
        cx.simulate_new_path_selection(|_| Some(picture.clone()));
        cx.run_until_parked();
        assert_eq!(fs::read(&picture).unwrap(), bytes, "{case}: self-pick");
        assert!(
            cx.read(|cx| view.read(cx).shared().unwrap().read(cx).dirty()),
            "{case}"
        );

        // Saving as PDF and then saving a follow-up edit keeps the original picture byte-for-byte intact.
        view.update_in(cx, |viewer, window, cx| {
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path(), "{case}");
        cx.simulate_new_path_selection(|_| Some(saved.clone()));
        cx.run_until_parked();
        assert_eq!(fs::read(&saved).unwrap(), edited, "{case}");
        assert_eq!(fs::read(&picture).unwrap(), bytes, "{case}: after save as");

        view.update_in(cx, |viewer, window, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.set_fake_publish_for_test();
            edits
                .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                .unwrap();
            assert!(viewer.commit_edits(edits, cx));
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
        });
        cx.run_until_parked();
        assert!(!cx.did_prompt_for_new_path(), "{case}");
        assert_eq!(
            fs::read(&picture).unwrap(),
            bytes,
            "{case}: after second save"
        );
        let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
        cx.run_until_parked();
        fs::remove_dir_all(dir).unwrap();
    }
}

#[gpui::test]
fn unedited_picture_ctrl_s_opens_save_dialog_while_clean_signed_or_protected_pdf_does_nothing(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::Store;
    use crate::viewport::tab::tests::{editable_tab, install, test_tab};
    use crate::workspace::document::SharedDocument;
    use gpui::AppContext as _;

    // 1. Unedited picture: Ctrl+S opens Save As proposing a PDF name, never touches the picture.
    let dir = crate::store::testing::scratch("clean-picture-ctrl-s");
    let dir = crate::store::fsio::resolve_destination(&dir).unwrap();
    let store = Store::open(&dir.join("store")).unwrap();
    let png = b"\x89PNG\r\n\x1a\nclean-picture-bytes";
    let picture = dir.join("photo.png");
    fs::write(&picture, png).unwrap();
    let blank = crate::whiteboard::build_blank_pdf(1);
    let converted = dir.join("converted.pdf");
    fs::write(&converted, &blank).unwrap();
    let mut edits = PilotEdit::viewed_picture(&store, &picture, &converted).unwrap();
    let working = edits.working().unwrap().path.clone();
    let revision = crate::engine::file_revision(&working).unwrap();
    edits.import(Vec::new(), &revision).unwrap();
    let grant = crate::application::grant::Grant::acquire(working).unwrap();
    let saved = dir.join("photo.pdf");

    install(cx, None, Some(store));
    cx.update(crate::field::install);
    cx.update(|cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .optimize_pdf_on_save_as = false;
    });
    let (host, cx) = cx.add_window_view(|window, cx| {
        let shared =
            cx.new(|cx| SharedDocument::new(saved.clone(), revision.clone(), Some(edits), cx));
        let viewer = cx.new(|cx| {
            let mut viewer = test_tab("clean-picture-ctrl-s", shared, &grant, window, cx);
            viewer.document.as_mut().unwrap().revision = revision.into();
            viewer
        });
        crate::viewport::chrome::ChromeViewerHost::new(viewer, window, cx)
    });
    let view = cx.update(|_, cx| host.read(cx).viewer());
    cx.refresh().unwrap();
    cx.run_until_parked();
    let gate = cx.update(|_, cx| {
        cx.global::<crate::workspace::session::Session>()
            .readers
            .push_open_gate()
    });

    cx.read(|cx| {
        let shared = view.read(cx).shared().unwrap().read(cx);
        assert!(!shared.dirty() && shared.requires_save_as && shared.save_needs_name());
    });
    view.update_in(cx, |viewer, window, cx| {
        let focus = viewer.focus_state(window, cx);
        assert!(Action::Reader(Command::Save).state(focus).enabled);
        viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|proposed| {
        assert_eq!(proposed, dir);
        None
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let shared = viewer.shared().unwrap().read(cx);
        assert!(!shared.dirty() && shared.requires_save_as && !shared.save_failed());
        assert!(viewer.editor.feedback_state().is_none());
    });
    assert!(!saved.exists());

    view.update_in(cx, |viewer, window, cx| {
        viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| Some(saved.clone()));
    cx.run_until_parked();
    assert_eq!(fs::read(&saved).unwrap(), blank);
    assert_eq!(fs::read(&picture).unwrap(), png);
    let _ = gate.send(Err(crate::engine::Error::new("closed", "closed")));
    cx.run_until_parked();
    fs::remove_dir_all(dir).unwrap();

    // 2. Unedited signed or password-protected PDF already on disk: Ctrl+S does nothing and shows no warning.
    for (case, signed, protected) in [
        ("clean-signed", true, false),
        ("clean-protected", false, true),
        ("clean-signed-and-protected", true, true),
    ] {
        let (pdf_dir, pdf_view, pdf_cx) = editable_tab(case, cx);
        pdf_cx.update(|_, cx| {
            let shared = pdf_view.read(cx).shared().unwrap().clone();
            shared.update(cx, |doc, _| {
                doc.requires_save_as = signed;
                doc.protected = protected;
            });
        });
        pdf_view.update_in(pdf_cx, |viewer, window, cx| {
            let shared = viewer.shared().unwrap().read(cx);
            assert!(!shared.dirty() && !shared.save_needs_name(), "{case}");
            let focus = viewer.focus_state(window, cx);
            assert!(
                !Action::Reader(Command::Save).state(focus).enabled,
                "{case}"
            );
            viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
            viewer.save_guarded(crate::viewport::controls::Saving::Save, window, cx);
        });
        pdf_cx.run_until_parked();
        assert!(!pdf_cx.did_prompt_for_new_path(), "{case}");
        pdf_cx.read(|cx| {
            let viewer = pdf_view.read(cx);
            assert!(viewer.dialog_kind().is_none(), "{case}");
            assert!(viewer.editor.feedback_state().is_none(), "{case}");
        });
        let _ = fs::remove_dir_all(pdf_dir);
    }
}
