use super::{Action, Command, NoteDraft, PilotEdit, Tool};
use crate::shell::commands::Origin;
use crate::viewport::tab::tests::{PAGE, editable_tab, linked};
use std::fs;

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
fn save_causes_have_messages_in_every_language(cx: &mut gpui::TestAppContext) {
    use crate::shell::catalog::{LANGUAGES, Strings};
    let (dir, view, cx) = editable_tab("save-languages", cx);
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
                viewer.editor.notice.unwrap()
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
            viewer.publish(None, false, cx);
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

#[gpui::test]
fn retry_after_failed_save_as_retries_copy_and_never_writes_original_or_reports_saved(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("failed-save-as-retry", cx);
    let copy_path = dir.join("copy.pdf");

    // Case 1: clean document A, Save As to copy B fails; retry must retry copy B, not clear failure as saved.
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.publish(Some(copy_path.clone()), false, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.shared().unwrap().read(cx).save_failed(),
            "failed Save As must mark save_failed"
        );
    });
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.editor.last_publish_target = None;
            viewer.save(cx);
        });
    });
    assert_eq!(
        cx.read(|cx| view.read(cx).editor.last_publish_target.clone()),
        Some(Some(copy_path.clone())),
        "retrying after failed Save As on a clean document must retry the copy, not treat it as saved"
    );
    cx.run_until_parked();

    // Case 2: dirty document A, Save As to copy B fails; retry must retry copy B, never write original A.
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
            viewer.publish(Some(copy_path.clone()), false, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.editor.last_publish_target = None;
            viewer.save(cx);
        });
    });
    assert_eq!(
        cx.read(|cx| view.read(cx).editor.last_publish_target.clone()),
        Some(Some(copy_path.clone())),
        "retrying after failed Save As on a dirty document must target the copy, never the original"
    );
    cx.run_until_parked();
    let _ = fs::remove_dir_all(dir);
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
        for tab in [&a, &b] {
            let viewer = tab.read(cx);
            assert!(viewer.note_draft(cx).is_none());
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
            assert!(viewer.editor.message.contains("no longer here"));
            assert_eq!(viewer.editor.last_publish_target, None);
        })
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn draft_commands_drop_an_empty_label_and_commit_before_a_tool_or_page_turn(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("draft-page-turn", cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let empty = NoteDraft::new(0, PAGE, [20., 80., 200., 120.], 22.).unwrap();
            viewer.edit_draft(empty, window, cx);
            let focus = viewer.focus_state(window, cx);
            for action in [
                Action::Reader(Command::Save),
                Action::Reader(Command::PageNavigation),
                Action::NextPage,
                Action::Draw,
                Action::Reader(Command::Print),
                Action::Find,
            ] {
                assert!(action.state(focus).enabled, "{action:?}");
            }
            assert!(!Action::PreviousPage.state(focus).enabled);
            viewer.run_action(Action::Reader(Command::Save), Origin::Menu, window, cx);
            assert!(!viewer.unsaved(cx));
            assert_eq!(viewer.editor.last_publish_target, None);
            viewer.edit_draft(sticky("Before drawing"), window, cx);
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
#[ignore = "requires evb-engine beside the test executable"]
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
            assert!(!viewer.editor.message.is_empty());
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
