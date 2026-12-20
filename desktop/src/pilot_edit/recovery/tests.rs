use super::*;
use crate::{
    pilot_edit::{Binding, Settled, mutation},
    store::{Store, directory::DocumentDirectory, manifest::Revision, testing::scratch},
};
use std::{fs, sync::Arc};

fn page(rotation: u16) -> PageBox {
    PageBox {
        view_box: [10., 20., 210., 120.],
        rotation,
        user_unit: 2.,
    }
}

fn directory() -> PathBuf {
    std::env::temp_dir().join("copied/document-store/documents/book")
}

fn manifest() -> Manifest {
    let mut manifest = Manifest::new("pdf".into(), None);
    manifest.current = Some(Revision::new(2, "r2.pdf".into(), 1024));
    manifest
}

/// The real AnnotationStore's captureCanonicalAnnotationRecovery for
/// createTextBox, createTextMarkup and one open editor on revision 2.
fn electron() -> Value {
    let mut record: Value = serde_json::from_str(include_str!("electron.json")).unwrap();
    record["annotationRecovery"]["workingCopyRef"] = json!(directory().join("document.pdf"));
    record
}

#[test]
fn rotated_crop_round_trips_in_pdf_user_space() {
    for rotation in [0, 90, 180, 270] {
        let page = page(rotation);
        for input in [[30., 90., 110., 100.], page.view_box] {
            let marker = Rect::from_pdf(page, input).unwrap();
            for (actual, expected) in marker.pdf(page).unwrap().into_iter().zip(input) {
                assert!((actual - expected).abs() < 1e-10);
            }
        }
    }
}

#[test]
fn electron_capture_replays_into_one_highlight_and_an_uncommitted_field() {
    let value = electron();
    let read = decode(&value, &directory(), &manifest(), "claimed", |_| {
        Some(page(0))
    })
    .unwrap();
    assert_eq!(read.generation, 3);
    assert_eq!(read.entities.len(), 1);
    let highlight = &read.entities[0];
    assert_eq!(highlight.identity.id, "new-mark");
    assert_eq!(highlight.fields["quads"].as_array().unwrap().len(), 2);
    assert_eq!(mutation(highlight)["contents"], "Highlight comment");
    assert_eq!(mutation(highlight)["author"], "Pilot");
    let note = &read.notes["claimed"];
    assert_eq!(note.text, "Untouched ܫܠܳܡܳܐ հայերեն");
    assert_eq!(note.generation, 5);
    assert_eq!(note.base.fields["rect"], json!([30., 60., 110., 70.]));
    assert_eq!(mutation(&note.base)["color"], json!([34, 51, 68]));
    assert_eq!(note.base.fields["fontSize"], 12);
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.history.recover(read.entities);
    edits.generation = read.generation;
    assert!(edits.note().is_none());
    assert_eq!(edits.highlight_overlay().unwrap().1.len(), 2);
    let output = encode(&edits, &read.notes, "book", 2).unwrap();
    let replay = decode(&output, &directory(), &manifest(), "other", |_| {
        Some(page(0))
    })
    .unwrap();
    assert_eq!(replay.notes, read.notes);
    assert_eq!(replay.entities[0], *edits.pending().next().unwrap());
    assert_eq!(
        output["annotationRecovery"]["payload"]["changedFields"],
        value["annotationRecovery"]["payload"]["changedFields"]
    );
}

#[test]
fn first_write_names_the_new_directory_and_reopens_linked_compositions_once() {
    let root = scratch("new-drafts");
    let source = root.join("book.pdf");
    let bytes = b"%PDF-1.7\n% fixture\n%%EOF\n";
    fs::write(&source, bytes).unwrap();
    let store = Store::open(&root.join("profile-copy/document-store")).unwrap();
    let edits = PilotEdit::new(source.clone(), Some(store.clone()));
    let permit = Arc::new(());
    let mut notes = NoteDrafts::new();
    for (tab, text) in [("left", "未確定"), ("right", "զեկույց")] {
        let mut note = NoteDraft::new(0, page(90), [30., 90., 110., 100.], 14.).unwrap();
        note.text = text.into();
        notes.insert(tab.into(), note);
    }
    let revision = crate::engine::file_revision(&source).unwrap();
    edits
        .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
        .unwrap();
    let id = edits.directory_id().unwrap();
    drop(edits);
    let document = DocumentDirectory::open(&store, &id).unwrap();
    let held = document.state().drafts.unwrap();
    let envelope = &held["annotationRecovery"];
    assert_eq!(envelope["artifactId"], "document-drafts");
    assert_eq!(envelope["documentInstanceId"], id);
    assert_eq!(envelope["workingByteRevision"], "1");
    assert!(envelope["workingCopyRef"].is_null());
    assert_eq!(envelope["payload"]["version"], 3);
    assert_eq!(envelope["payload"]["entities"].as_array().unwrap().len(), 2);
    let (edits, restored) = PilotEdit::recover(source.clone(), &store, document, "right", |_| {
        Some(page(90))
    })
    .unwrap();
    assert!(!edits.dirty());
    assert!(edits.note().is_none());
    for (tab, draft) in notes {
        assert_eq!(restored[&tab].text, draft.text);
        assert_eq!(restored[&tab].base.identity, draft.base.identity);
    }
    edits
        .store_drafts(&revision, &NoteDrafts::new(), &Arc::downgrade(&permit))
        .unwrap();
    drop(edits);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    assert!(directory.state().drafts.is_none());
    assert_eq!(fs::read(source).unwrap(), bytes);
    drop(directory);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_undone_saved_highlight_reopens_as_one_deletion() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits
        .highlight(
            0,
            page(180),
            &[[30., 100., 110., 100., 30., 90., 110., 90.]],
        )
        .unwrap();
    let id = edits.pending().next().unwrap().identity.id.clone();
    let save = edits.history.begin_save(None);
    edits
        .history
        .settle(
            save,
            Settled::Published(&[Binding {
                annotation_id: id.clone(),
                pdf_ref: "16 0 R".into(),
            }]),
        )
        .unwrap();
    assert!(edits.undo());
    let output = encode(&edits, &NoteDrafts::new(), "book", 2).unwrap();
    assert_eq!(
        output["annotationRecovery"]["payload"]["changedFields"][&id],
        json!(["deleted"])
    );
    let read = decode(&output, &directory(), &manifest(), "tab", |_| {
        Some(page(180))
    })
    .unwrap();
    let mut next = PilotEdit::new("unused.pdf".into(), None);
    next.history.recover(read.entities);
    assert!(next.dirty());
    assert_eq!(
        next.removed().collect::<Vec<_>>(),
        vec![(0, "16R".to_string())]
    );
    assert!(next.highlight_overlay().is_none());
}

#[test]
fn reject_the_entire_plan_when_one_record_cannot_be_replayed() {
    for (pointer, replacement) in [
        ("/workingByteRevision", json!("1")),
        ("/workingCopyRef", json!(directory().join("wrong.pdf"))),
        ("/workingCopyRef", Value::Null),
        ("/documentInstanceId", json!("")),
        ("/annotationMutationGeneration", json!(0)),
        ("/payload/version", json!(4)),
        (
            "/payload/entities/0/text",
            json!("existing text that Cancel must preserve"),
        ),
        ("/payload/annotationReadRevision", json!("99")),
        ("/payload/metadata", json!({"bookmarks":[]})),
        ("/payload/changedFields/new-label", json!(["text"])),
        (
            "/payload/heldFields",
            json!({"new-mark":{"color":"unknown"}}),
        ),
        ("/payload/entities/1/identity/id", json!("new-label")),
        ("/payload/entities/1/kind", json!("placed-image")),
        ("/payload/entities/1/quadPoints/0/width", json!(-0.1)),
        ("/payload/entities/1/color", json!("#foo123")),
        ("/payload/entities/1/subtype", json!("Underline")),
        ("/payload/entities/1/pageIndex", json!(1)),
        ("/payload/drafts/0/geometry/top", json!(1.2)),
        ("/payload/drafts/0/annotationId", json!("detached")),
        ("/payload/drafts/0/canonicalRevision", json!(1)),
        ("/payload/drafts/0/generation", json!(MAX_SAFE + 1)),
    ] {
        let mut record = electron();
        *record["annotationRecovery"].pointer_mut(pointer).unwrap() = replacement;
        assert!(
            decode(&record, &directory(), &manifest(), "tab", |n| (n == 0)
                .then(|| page(0)))
            .is_err(),
            "{pointer}"
        );
    }
}

#[test]
fn only_the_next_reader_upgrades_the_old_native_envelope() {
    let legacy_record = json!({"annotationRecovery":{
        "workingByteRevision":"native", "documentInstanceId":"",
        "payload":{"native":1,"entities":[],"noteDraft":{"page":1,"rect":[30.,90.,110.,100.],"text":"legacy"}}
    }});
    assert!(
        decode(&legacy_record, &directory(), &manifest(), "tab", |_| Some(
            page(0)
        ))
        .is_err()
    );
    let recovered = legacy(&legacy_record, "tab", |_| Some(page(0))).unwrap();
    let edits = PilotEdit::new("unused.pdf".into(), None);
    let output = encode(&edits, &recovered.notes, "book", 2).unwrap();
    let read = decode(&output, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
    assert_eq!(read.notes["tab"].text, "legacy");
}
