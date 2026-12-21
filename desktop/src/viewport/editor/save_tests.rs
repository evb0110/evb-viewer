use crate::viewport::tab::tests::editable_tab;
use gpui::Modifiers;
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
    let button = cx
        .read(|cx| {
            view.read(cx)
                .edit_buttons
                .iter()
                .find(|(id, _)| *id == "save-refusal-as")
                .map(|(_, b)| b.center())
        })
        .expect("the conflict offers Save As");
    cx.simulate_click(button, Modifiers::none());
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(viewer.edit_snapshot().unwrap().1.dirty());
        assert!(!viewer.editor.busy());
        assert_eq!(viewer.editor.notice, Some("status.unsavedChanges"));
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
