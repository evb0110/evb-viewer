use crate::viewport::tab::tests::editable_tab;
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
        assert!(
            !view.read(cx).editor.tools_shown(),
            "save conflict must not pop open the annotation edit strip"
        );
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
        assert!(!viewer.editor.tools_shown());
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
            // 1. Clean save (no-op) must not open the edit strip or leave a stuck notice.
            viewer.publish(None, false, cx);
            assert!(
                !viewer.editor.tools_shown(),
                "clean save must not open the annotation edit strip"
            );
            assert_eq!(
                viewer.editor.notice, None,
                "clean save must not leave status.allSaved stuck in editor.notice"
            );

            // 2. Save refusal routes to a toast with Save As action without opening edit strip.
            viewer.save_refused(crate::engine::Error::new("conflict", "conflict"), cx);
            assert!(
                !viewer.editor.tools_shown(),
                "save refusal must not open the annotation edit strip"
            );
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

            // 3. Page-op progress and error feedback do not open edit strip and route to toast.
            viewer.editor.feedback_key("errors.pageOps.rotate");
            assert!(
                !viewer.editor.tools_shown(),
                "page-op error feedback must not open the annotation edit strip"
            );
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
