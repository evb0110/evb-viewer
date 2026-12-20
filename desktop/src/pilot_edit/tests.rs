use super::*;

fn page() -> PageBox {
    PageBox {
        view_box: [10., 20., 210., 120.],
        rotation: 0,
        user_unit: 2.,
    }
}

#[test]
fn cropped_markers_follow_intrinsic_rotation() {
    for (rotation, expected) in [
        (0, [0.1, 0.2, 0.4, 0.1]),
        (90, [0.7, 0.1, 0.1, 0.4]),
        (180, [0.5, 0.7, 0.4, 0.1]),
        (270, [0.2, 0.5, 0.1, 0.4]),
    ] {
        let q = [30., 100., 110., 100., 30., 90., 110., 90.];
        let (bounds, _) = geometry::markers(PageBox { rotation, ..page() }, &[q]).unwrap();
        let rect = json!(bounds);
        for (field, value) in ["left", "top", "width", "height"].iter().zip(expected) {
            assert!((rect[field].as_f64().unwrap() - value).abs() < 1e-10);
        }
    }
}

#[test]
fn unrepresentable_selection_is_not_silently_replaced_by_its_bounds() {
    let mut session = PilotEdit::new("unused.pdf".into(), None);
    assert!(session.highlight(0, page(), &[]).is_err());
    assert!(
        session
            .highlight(0, page(), &[[30., 100., 110., 100., 31., 90., 111., 90.]])
            .is_err()
    );
    assert!(!session.undo());
}

#[test]
fn preview_refusal_keeps_the_note_mutation_and_undo_history() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let note = entity(
        Kind::TextBox,
        0,
        json!({ "text": "ܫܠܳܡܳܐ", "rect": [10., 20., 140., 60.], "fontSize": 12. }),
    );
    let id = note.identity.id.clone();
    edits.appearances.insert(
        id.clone(),
        Arc::new(Appearance {
            digest: "current".into(),
            document: "pdf".into(),
        }),
    );
    edits.push(note).unwrap();
    let mutation = mutation(edits.history.annotations().get(&id).unwrap());
    assert!(!edits.discard_preview("superseded"));
    assert_eq!(edits.displays().count(), 1);
    assert!(edits.discard_preview("current"));
    assert!(edits.appearance().is_none());
    assert_eq!(edits.displays().count(), 0);
    assert!(edits.dirty());
    assert!(edits.undo());
    assert!(!edits.dirty());
    assert!(edits.redo());
    assert_eq!(edits.note().unwrap().text, "ܫܠܳܡܳܐ");
    assert_eq!(
        super::mutation(edits.history.annotations().get(&id).unwrap()),
        mutation
    );
}

#[test]
fn the_pilot_keeps_one_highlight_and_one_note_live() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let quad = [[30., 100., 110., 100., 30., 90., 110., 90.]];
    edits.highlight(0, page(), &quad).unwrap();
    assert_eq!(
        edits.highlight(0, page(), &quad).unwrap_err().code,
        "pilot-limit"
    );
    assert!(edits.undo());
    edits.highlight(0, page(), &quad).unwrap();
    assert!(!edits.redo(), "a new edit discards the redo tail");
    assert_eq!(edits.highlight_overlay().unwrap().0, 1);
}

#[test]
fn saved_references_become_display_deletes_after_undo() {
    assert_eq!(compact_reference("12 0 R").as_deref(), Some("12R"));
    assert_eq!(compact_reference("12 3 R").as_deref(), Some("12R3"));
    assert_eq!(compact_reference("12R"), None);
}

#[test]
fn recovered_working_bytes_are_publishable_without_replaying_annotations() {
    use crate::store::directory::MutationResult;
    use std::fs;
    let root = store::testing::scratch("recovered-publication");
    let source = root.join("source.pdf");
    let original = b"%PDF-1.7\n% source\n%%EOF\n";
    let delta = b"\n% materialized edit\n%%EOF\n";
    fs::write(&source, original).unwrap();
    let store = Store::open(&root.join("profile-copy/document-store")).unwrap();
    let mut directory = DocumentDirectory::create(
        &store,
        Name::File("source.pdf"),
        Some("work".into()),
        Init::Destination(&source),
    )
    .unwrap();
    assert!(matches!(
        directory
            .mutate(None, Mutation::new(Change::Append(delta)))
            .unwrap(),
        MutationResult::Committed(_)
    ));
    drop(directory);
    let directory = DocumentDirectory::open(&store, "work").unwrap();
    let (mut recovered, drafts) =
        PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
    assert!(recovered.dirty());
    assert!(drafts.is_empty());
    assert!(!recovered.history.dirty());
    assert_eq!(fs::read(&source).unwrap(), original);
    assert_eq!(recovered.save(None, "").unwrap(), Saved::Done);
    assert_eq!(
        fs::read(&source).unwrap(),
        [original.as_slice(), delta.as_slice()].concat()
    );
    assert!(!recovered.dirty());
    assert_eq!(recovered.save(None, "").unwrap_err().code, "unchanged");
    recovered.retire(false).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_cancelled_draft_worker_does_not_reopen_a_retired_document() {
    let edits = PilotEdit::new("unreachable.pdf".into(), None);
    let permit = Arc::new(());
    let pending = Arc::downgrade(&permit);
    drop(permit);
    edits.retire(true).unwrap();
    let notes = NoteDrafts::from([(
        "tab".to_owned(),
        NoteDraft::new(0, page(), [30., 90., 110., 100.], 14.).unwrap(),
    )]);
    edits.store_drafts("", &notes, &pending).unwrap();
    assert!(edits.directory_id().is_none());
}
