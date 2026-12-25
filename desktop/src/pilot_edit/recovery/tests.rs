use super::*;
use crate::{
    pilot_edit::{Binding, Settled, kinds},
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
fn a_markup_and_its_open_comment_are_recovered_separately() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits
        .highlight(0, page(0), &[[30., 100., 110., 100., 30., 90., 110., 90.]])
        .unwrap();
    let host = edits.live().next().unwrap().clone();
    let draft = NoteDraft {
        existing: true,
        grows: None,
        base: Arc::new(host.clone()),
        style: Default::default(),
        generation: 1,
        recovered: false,
        recovered_style_keys: Default::default(),
        recovered_changed_fields: Default::default(),
        text: "draft comment".into(),
    };
    let notes = NoteDrafts::from([("tab".into(), draft)]);
    let mut output = encode(&edits, &notes, "book", 2).unwrap().unwrap();
    let read = decode(&output, &directory(), &manifest(), "claimed", |_| {
        Some(page(0))
    })
    .unwrap();
    assert_eq!(read.notes, notes);
    assert_eq!(read.entities, [host], "closing the draft keeps the markup");
    // The predecessor knows no draft of a markup: it finds the text in the markup itself.
    let payload = &mut output["annotationRecovery"]["payload"];
    assert_eq!(payload["drafts"], json!([]));
    assert_eq!(payload["entities"][0]["contents"], "draft comment");
    payload["entities"][0]["identity"][DRAFT_EDITOR]["draft"]["geometry"] =
        json!({"left": 0.1, "top": 0.1, "width": 0.3, "height": 0.2});
    assert!(
        decode(&output, &directory(), &manifest(), "claimed", |_| Some(
            page(0)
        ))
        .is_err()
    );
}

/// The predecessor's `useAnnotationNoteWindows` names every open comment a note.
#[test]
fn a_markup_comment_open_in_the_predecessor_is_recovered() {
    let mut record = electron();
    let payload = &mut record["annotationRecovery"]["payload"];
    let revision = payload["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entity| entity["identity"]["id"] == "new-mark")
        .unwrap()["revision"]
        .clone();
    payload["entities"]
        .as_array_mut()
        .unwrap()
        .retain(|entity| entity["identity"]["id"] == "new-mark");
    payload["changedFields"]
        .as_object_mut()
        .unwrap()
        .retain(|id, _| id == "new-mark");
    payload["drafts"] = json!([{"kind": "note", "annotationId": "new-mark",
        "canonicalRevision": revision, "text": "Still typing", "generation": 1}]);
    let read = decode(&record, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
    assert_eq!(read.entities.len(), 1);
    assert_eq!(read.entities[0].fields["contents"], "Highlight comment");
    assert_eq!(read.notes["tab"].text, "Still typing");
    assert!(read.notes["tab"].markup_comment());
}

/// What the predecessor stores after it took over a record of this app: its own working copy, no revision
/// raised, and every changed entity at least one revision above its saved one.
fn rewritten_by_the_predecessor(record: &Value) -> Value {
    let mut record = record.clone();
    let recovery = &mut record["annotationRecovery"];
    recovery["workingCopyRef"] = json!(directory().join("document.pdf"));
    let changed = recovery["payload"]["changedFields"].clone();
    for entity in recovery["payload"]["entities"].as_array_mut().unwrap() {
        if changed
            .get(entity["identity"]["id"].as_str().unwrap())
            .is_some()
        {
            let revision = entity["revision"].as_i64().unwrap();
            let persisted = entity["persistedRevision"].as_i64().unwrap();
            entity["persistedRevision"] = json!(persisted.min(revision - 1));
        }
        let identity = entity["identity"].as_object_mut().unwrap();
        identity.retain(|key, _| key == "id" || key == "pdfRef");
    }
    record
}

/// A saved highlight without another change: the predecessor sees its new comment as a change of
/// `contents`, this app an open editor over the saved one.
#[test]
fn an_open_comment_on_a_saved_markup_reads_as_its_change_in_the_predecessor() {
    let mut seed = read_of_the_same_bytes();
    let host = seed
        .iter_mut()
        .find(|e| e.identity.id == "anno_u1")
        .unwrap();
    host.fields.insert("subtype".into(), json!("Highlight"));
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(seed, "2").unwrap();
    let mut draft = NoteDraft::editing(edits.get("anno_u1").unwrap()).unwrap();
    let committed = draft.text.clone();
    draft.text = "Typed over it".into();
    let notes = NoteDrafts::from([("tab".into(), draft)]);
    let record = encode(&edits, &notes, "book", 2).unwrap().unwrap();
    let payload = &record["annotationRecovery"]["payload"];
    assert_eq!(payload["drafts"], json!([]));
    assert_eq!(payload["changedFields"], json!({"anno_u1": ["contents"]}));
    assert_eq!(payload["entities"][0]["contents"], "Typed over it");
    let read = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert!(read.changed_fields.is_empty());
    assert_eq!(read.entities[0].fields["contents"], json!(committed));
    assert!(!read.entities[0].is_dirty());
    assert_eq!(read.notes["tab"].text, "Typed over it");
    assert!(read.notes["tab"].has_local_changes());
    // The predecessor took the comment as accepted, and this app takes it back as such.
    let back = decode(
        &rewritten_by_the_predecessor(&record),
        &directory(),
        &manifest(),
        "tab",
        |_| Some(square_page()),
    )
    .unwrap();
    assert!(back.notes.is_empty());
    assert_eq!(back.entities[0].fields["contents"], "Typed over it");
    assert!(back.entities[0].is_dirty());
    assert_eq!(
        back.changed_fields["anno_u1"],
        BTreeSet::from(["contents".to_owned()])
    );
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
    assert_eq!(highlight.fields["quadPoints"].as_array().unwrap().len(), 2);
    let hint = &kinds::payload(std::slice::from_ref(highlight), &[], &[page(0)]).unwrap()["markup"]
        ["hints"][0];
    assert_eq!(hint["contents"], "Highlight comment");
    assert_eq!(hint["author"], "Pilot");
    let note = &read.notes["claimed"];
    assert_eq!(note.text, "Untouched ܫܠܳܡܳܐ հայերեն");
    assert_eq!(note.generation, 5);
    let request = kinds::text_box(&note.base, page(0)).unwrap();
    assert_eq!(request["rect"], json!([30., 60., 110., 70.]));
    assert_eq!(request["color"], json!([34, 51, 68]));
    assert_eq!(note.base.fields["fontSize"], 12);
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    Arc::make_mut(&mut edits.history).recover(read.entities, read.changed_fields);
    edits.generation = read.generation;
    assert!(edits.note_edits(&[page(0)]).added.is_empty());
    assert_eq!(edits.overlays().count(), 1);
    let output = encode(&edits, &read.notes, "book", 2).unwrap().unwrap();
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
fn annotation_import_checkpoints_new_ink_without_overwriting_recovery() {
    let root = scratch("pending-read");
    let source = root.join("book.pdf");
    fs::write(&source, b"%PDF-1.7\n% fixture\n%%EOF\n").unwrap();
    let store = Store::open(&root.join("document-store")).unwrap();
    let revision = crate::engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    let permit = Arc::new(());
    let stroke = edits
        .ink(0, &[vec![[0.1, 0.1], [0.3, 0.3]]], "#123456", 2., 1.)
        .unwrap();
    edits
        .clone()
        .store_drafts(&revision, &NoteDrafts::new(), &Arc::downgrade(&permit))
        .unwrap();
    let id = edits
        .directory_id()
        .expect("ink is durable during the first read");
    drop(edits);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let original = directory.drafts().unwrap().unwrap();
    let (mut edits, notes) =
        PilotEdit::recover(source, &store, directory, "tab", |_| Some(page(0))).unwrap();
    assert!(edits.get(&stroke).is_some());
    let second = edits
        .ink(0, &[vec![[0.7, 0.4], [0.9, 0.6]]], "#abcdef", 3., 1.)
        .unwrap();
    edits
        .clone()
        .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
        .unwrap();
    assert_eq!(
        edits
            .document
            .directory
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .drafts()
            .unwrap(),
        Some(original)
    );
    edits.import(Vec::new(), &revision).unwrap();
    assert!(edits.get(&stroke).is_some());
    assert!(edits.get(&second).is_some());
    edits
        .clone()
        .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
        .unwrap();
    let source = edits.source();
    drop(edits);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let (reopened, _) =
        PilotEdit::recover(source, &store, directory, "tab", |_| Some(page(0))).unwrap();
    assert!(reopened.get(&stroke).is_some());
    assert!(reopened.get(&second).is_some());
    drop(reopened);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn first_write_names_the_new_directory_and_reopens_linked_compositions_once() {
    let root = scratch("new-drafts");
    let source = root.join("book.pdf");
    let bytes = b"%PDF-1.7\n% fixture\n%%EOF\n";
    fs::write(&source, bytes).unwrap();
    let store = Store::open(&root.join("profile-copy/document-store")).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(Vec::new(), "1").unwrap();
    let permit = Arc::new(());
    let mut notes = NoteDrafts::new();
    for (tab, text) in [("left", "未確定"), ("right", "զեկույց")] {
        let mut note = NoteDraft::new(0, page(90), [30., 90., 110., 100.], 14.).unwrap();
        note.text = text.into();
        notes.insert(tab.into(), note);
    }
    let revision = crate::engine::file_revision(&source).unwrap();
    edits
        .clone()
        .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
        .unwrap();
    let id = edits.directory_id().unwrap();
    drop(edits);
    let document = DocumentDirectory::open(&store, &id).unwrap();
    let held = document.drafts().unwrap().unwrap();
    let envelope = &held["annotationRecovery"];
    assert_eq!(envelope["artifactId"], "document-drafts");
    assert_eq!(envelope["documentInstanceId"], id);
    assert_eq!(envelope["workingByteRevision"], "1");
    assert!(envelope["workingCopyRef"].is_null());
    assert_eq!(envelope["payload"]["version"], 3);
    assert_eq!(envelope["payload"]["entities"].as_array().unwrap().len(), 2);
    let (mut edits, restored) =
        PilotEdit::recover(source.clone(), &store, document, "right", |_| {
            Some(page(90))
        })
        .unwrap();
    edits.import(Vec::new(), "1").unwrap();
    assert!(!edits.dirty());
    assert!(edits.note_edits(&[page(90)]).added.is_empty());
    for (tab, draft) in notes {
        assert_eq!(restored[&tab].text, draft.text);
        assert_eq!(restored[&tab].base.identity, draft.base.identity);
    }
    edits
        .clone()
        .store_drafts(&revision, &NoteDrafts::new(), &Arc::downgrade(&permit))
        .unwrap();
    drop(edits);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    assert!(directory.drafts().unwrap().is_none());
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
    let save = Arc::make_mut(&mut edits.history).begin_save(None);
    Arc::make_mut(&mut edits.history)
        .settle(
            save,
            Settled::Published(&[Binding {
                annotation_id: id.clone(),
                pdf_ref: "16 0 R".into(),
            }]),
        )
        .unwrap();
    assert!(edits.undo());
    let output = encode(&edits, &NoteDrafts::new(), "book", 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        output["annotationRecovery"]["payload"]["changedFields"][&id],
        json!(["deleted"])
    );
    let read = decode(&output, &directory(), &manifest(), "tab", |_| {
        Some(page(180))
    })
    .unwrap();
    let mut next = PilotEdit::new("unused.pdf".into(), None);
    Arc::make_mut(&mut next.history).recover(read.entities, read.changed_fields);
    assert!(next.dirty());
    assert_eq!(
        next.removed().collect::<Vec<_>>(),
        vec![(0, "16R".to_string())]
    );
    assert_eq!(next.overlays().count(), 0);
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
        ("/payload/entities/1/subtype", json!("Bold")),
        (
            "/payload/entities/1/identity",
            json!({"id": "new-mark", "pdfRef": "12 0 R"}),
        ),
        ("/payload/entities/0/rect/width", json!(0)),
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
fn the_old_native_envelope_is_read_in_every_product() {
    let legacy_record = json!({"annotationRecovery":{
        "workingByteRevision":"native", "documentInstanceId":"",
        "payload":{"native":1,"entities":[],"noteDraft":{"page":1,"rect":[30.,90.,110.,100.],"text":"legacy"}}
    }});
    let recovered = decode(&legacy_record, &directory(), &manifest(), "tab", |_| {
        Some(page(0))
    })
    .unwrap();
    let edits = PilotEdit::new("unused.pdf".into(), None);
    let output = encode(&edits, &recovered.notes, "book", 2)
        .unwrap()
        .unwrap();
    let read = decode(&output, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
    assert_eq!(read.notes["tab"].text, "legacy");
}

/// The real AnnotationStore's captureCanonicalAnnotationRecovery over the engine's parse of every kind
/// (`kinds.parse.json`) after M17 edits: a saved square moved, a saved ink deleted, a saved note's text
/// and position changed, a saved underline recoloured, and a new squiggly, sticky note, arrow and ink.
fn electron_m17() -> Value {
    let mut record: Value = serde_json::from_str(include_str!("electron-m17.json")).unwrap();
    record["annotationRecovery"]["workingCopyRef"] = json!(directory().join("document.pdf"));
    record
}

fn read_of_the_same_bytes() -> Vec<Entity> {
    serde_json::from_str::<Vec<Value>>(include_str!("../kinds.parse.json"))
        .unwrap()
        .iter()
        .filter_map(kinds::from_parse)
        .collect()
}

fn square_page() -> PageBox {
    PageBox {
        view_box: [0., 0., 200., 200.],
        rotation: 0,
        user_unit: 1.,
    }
}

#[test]
fn electron_m17_capture_replays_every_kind_onto_the_read_of_its_bytes() {
    let value = electron_m17();
    let read = decode(&value, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert_eq!(read.entities.len(), 8);
    assert!(read.notes.is_empty());
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    Arc::make_mut(&mut edits.history).recover(read.entities, read.changed_fields);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    assert!(edits.dirty());
    let square = edits.get("evb-shape:anno_s1").unwrap();
    assert_eq!(square.identity.pdf_ref.as_deref(), Some("15 0 R"));
    assert_eq!(square.fields["rect"]["left"], 0.2);
    assert!(edits.get("evb-shape:anno_ink").is_none());
    assert_eq!(
        edits.removed().collect::<Vec<_>>(),
        vec![(0, "17R".to_owned())]
    );
    assert_eq!(
        edits.get("anno_n1").unwrap().fields["contents"],
        "ܫܠܡܐ edited"
    );
    assert_eq!(edits.get("anno_u1").unwrap().fields["color"], "#aa0000");
    for id in ["new-squiggly", "new-note", "new-arrow", "new-ink"] {
        assert!(edits.get(id).unwrap().identity.pdf_ref.is_none(), "{id}");
    }
    // What a Save would write: in place for the saved ones, created for the new ones.
    let written: Vec<Entity> = edits.pending().cloned().collect();
    let payload = kinds::payload(&written, &[], &[square_page()]).unwrap();
    assert_eq!(payload["updates"][0]["objectNumber"], 5);
    assert_eq!(payload["notes"][0]["stableKey"], "new-note");
    let shapes = payload["shapes"]["shapes"].as_array().unwrap();
    assert_eq!(shapes.len(), 3);
    assert_eq!(shapes[0]["annotationId"], "15 0 R");
    assert_eq!(payload["markup"]["hints"].as_array().unwrap().len(), 2);
    // The native draft of the same state reads back the same, with the predecessor's changed fields.
    let output = encode(&edits, &NoteDrafts::new(), "book", 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        output["annotationRecovery"]["payload"]["changedFields"],
        value["annotationRecovery"]["payload"]["changedFields"]
    );
    let replay = decode(&output, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    let expected: Vec<Entity> = edits
        .history
        .annotations()
        .pending_changes()
        .into_iter()
        .filter(|(_, fields)| !fields.is_empty())
        .map(|(entity, _)| portable(entity.clone()))
        .collect();
    assert_eq!(replay.entities, expected);
}

#[test]
fn a_draft_with_a_later_stage_type_is_refused_and_left_as_it_was() {
    let root = scratch("unsupported-drafts");
    let source = root.join("book.pdf");
    fs::write(&source, b"%PDF-1.7\n% fixture\n%%EOF\n").unwrap();
    let store = Store::open(&root.join("profile-copy/document-store")).unwrap();
    let mut document = DocumentDirectory::create(
        &store,
        crate::store::directory::Name::File("book.pdf"),
        Some("book".into()),
        crate::store::directory::Init::Destination(&source),
    )
    .unwrap();
    for (pointer, value) in [
        (
            "/annotationRecovery/payload/metadata",
            json!({"pageLabels": [{"start": 0, "style": "D"}]}),
        ),
        ("/scanCleanup", json!({"version": 1, "pages": []})),
        (
            "/pageOperations",
            json!([{"kind": "rotate", "pageIndex": 0}]),
        ),
        // M18: the record's metadata, each part under its own key and in its schema.
        (
            "/metadata",
            json!({"openingPage": {"revision": 4, "dirty": true, "items": null}}),
        ),
        (
            "/metadata",
            json!({"openingPage": {"revision": 4, "dirty": true}}),
        ),
        (
            "/metadata",
            json!({"bookmarks": {"revision": 4, "dirty": true, "ranges": []}}),
        ),
        (
            "/metadata",
            json!({"pageLabels": {"revision": 4, "dirty": true, "items": []}}),
        ),
        ("/metadata", bookmarks_with("pageYRatio", json!(2))),
        (
            "/metadata",
            bookmarks_with("originalAction", json!({"dict": [["S", "GoTo"]]})),
        ),
        (
            "/metadata",
            bookmarks_with("originalAction", deep_action(70)),
        ),
        (
            "/metadata",
            bookmarks_with(
                "originalDestination",
                json!({"kind": "XYZ", "sourceTarget": 0, "coordinates": [1]}),
            ),
        ),
        (
            "/metadata",
            bookmarks_with(
                "originalDestination",
                json!({"kind": "Fit", "sourceTarget": {"num": 0, "gen": 0}, "coordinates": []}),
            ),
        ),
        (
            "/metadata",
            bookmarks_with("originalNamedDest", json!({"name": "x", "hex": [1]})),
        ),
    ] {
        let mut record = electron_m17();
        record["annotationRecovery"]["workingCopyRef"] = Value::Null;
        record["annotationRecovery"]["documentInstanceId"] = json!("book");
        record["annotationRecovery"]["workingByteRevision"] = json!("1");
        record["annotationRecovery"]["payload"]["annotationReadRevision"] = json!("1");
        match record.pointer_mut(pointer) {
            Some(slot) => *slot = value,
            None => {
                record[pointer.trim_start_matches('/')] = value;
            }
        }
        let expected = document.snapshot().current.as_ref().map(|c| c.id);
        document
            .set_drafts(
                expected,
                Some(record.clone()),
                crate::store::directory::DraftGuard::default(),
            )
            .unwrap();
        let held = document.drafts().unwrap().unwrap();
        drop(document);
        let reopened = DocumentDirectory::open(&store, "book").unwrap();
        let refused = PilotEdit::recover(source.clone(), &store, reopened, "tab", |_| {
            Some(square_page())
        });
        assert!(refused.is_err(), "{pointer}");
        document = DocumentDirectory::open(&store, "book").unwrap();
        assert_eq!(document.drafts().unwrap().unwrap(), held, "{pointer}");
    }
    drop(document);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_image_without_its_bytes_or_on_a_missing_page_is_refused() {
    let raster = crate::pilot_edit::raster(&tiny_png()).unwrap();
    let image = |image: Value, page_index: u32| {
        let mut record = electron_m17();
        let payload = &mut record["annotationRecovery"]["payload"];
        payload["entities"][4] = json!({"kind": "placed-image", "identity": {"id": "new-image"},
            "pageIndex": page_index, "revision": 0, "persistedRevision": -1, "deleted": false,
            "author": null, "createdAt": 1780000000000u64, "modifiedAt": null,
            "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2}, "rotation": 0, "image": image});
        payload["changedFields"]
            .as_object_mut()
            .unwrap()
            .remove("new-squiggly");
        payload["changedFields"]["new-image"] = json!([
            "kind",
            "pageIndex",
            "deleted",
            "author",
            "rect",
            "rotation",
            "image"
        ]);
        decode(&record, &directory(), &manifest(), "tab", |n| {
            (n == 0).then(square_page)
        })
    };
    assert!(image(raster.clone(), 0).is_ok());
    // A stored image's reference alone cannot create a new annotation: its bytes are unresolved.
    let stored = json!({"objectNumber": 12, "generationNumber": 0, "byteLength": 8, "sha256": "a".repeat(64)});
    assert!(image(stored, 0).is_err());
    let mut without_bytes = raster.clone();
    without_bytes.as_object_mut().unwrap().remove("dataBase64");
    assert!(image(without_bytes, 0).is_err());
    let mut bad_digest = raster.clone();
    bad_digest["sha256"] = json!("a".repeat(64));
    assert!(
        image(bad_digest, 0).is_err(),
        "bytes that are not the named image"
    );
    let mut short = raster.clone();
    short["byteLength"] = json!(raster["byteLength"].as_u64().unwrap() + 1);
    assert!(image(short, 0).is_err());
    assert!(
        image(raster, 3).is_err(),
        "a page the document does not have"
    );
}

/// The real capture with open editors on a saved note and a saved label (no changed fields), and a new
/// sticky note and ink stroke. Electron writes no owner; the native extension gives each editor its tab.
#[test]
fn electron_editors_on_saved_annotations_reopen_with_their_text() {
    let mut record: Value =
        serde_json::from_str(include_str!("electron-m17-editors.json")).unwrap();
    record["annotationRecovery"]["workingCopyRef"] = json!(directory().join("document.pdf"));
    let unowned = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    });
    assert!(
        unowned.is_err(),
        "two editors cannot both be the claiming tab's"
    );
    let drafts = &mut record["annotationRecovery"]["payload"]["drafts"];
    drafts[0]["ownerTabId"] = json!("left");
    drafts[1]["ownerTabId"] = json!("right");
    let read = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert_eq!(read.entities.len(), 2, "the sticky note and the stroke");
    assert_eq!(read.notes["left"].text, "typing ܫܠܡܐ");
    assert!(read.notes["left"].sticky_note());
    assert_eq!(read.notes["right"].text, "box edited");
    assert_eq!(read.notes["right"].base.fields["rect"]["top"], 0.7);
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    Arc::make_mut(&mut edits.history).recover(read.entities, read.changed_fields);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    let output = encode(&edits, &read.notes, "book", 2).unwrap().unwrap();
    let payload = &output["annotationRecovery"]["payload"];
    assert_eq!(
        payload["changedFields"],
        record["annotationRecovery"]["payload"]["changedFields"]
    );
    assert_eq!(payload["drafts"].as_array().unwrap().len(), 2);
    let replay = decode(&output, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert_eq!(replay.notes["left"].text, "typing ܫܠܡܐ");
    // Committing the reopened editor changes the saved note in place.
    let mut note = replay.notes["left"].clone();
    note.text = "committed".into();
    edits.accept_sticky(note).unwrap();
    let saved = edits.get("anno_n1").unwrap();
    assert_eq!(saved.fields["contents"], "committed");
    assert_eq!(saved.identity.pdf_ref.as_deref(), Some("5 0 R"));
}

#[test]
fn label_grips_recover_a_move_separately_from_the_saved_or_pending_box() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    for pending in [false, true] {
        if pending {
            edits
                .update("anno_t1", Map::from_iter([("text".into(), json!("First"))]))
                .unwrap();
        }
        let base = edits.get("anno_t1").unwrap();
        let mut note = NoteDraft::editing(base).unwrap();
        let moved = json!({"left":0.15,"top":0.22,"width":0.5,"height":0.18});
        note.restyle_label("rect", moved.clone());
        let notes = NoteDrafts::from([("tab".into(), note)]);
        let record = encode(&edits, &notes, "book", 2).unwrap().unwrap();
        let recovered = decode(&record, &directory(), &manifest(), "tab", |_| {
            Some(square_page())
        })
        .unwrap();
        let draft = &recovered.notes["tab"];
        assert_eq!(draft.label_field("rect"), Some(&moved));
        assert!(draft.style_changed(base));
        if pending {
            assert_eq!(recovered.entities[0].fields["rect"], base.fields["rect"]);
        }
    }
}

#[test]
fn an_open_label_recovers_whether_it_still_grows_with_its_text() {
    let placed = crate::pilot_edit::geometry::Rect {
        left: 0.1,
        top: 0.2,
        width: 0.3,
        height: 0.1,
    };
    for grows in [None, Some(placed)] {
        for written in [false, true] {
            let mut edits = PilotEdit::new("unused.pdf".into(), None);
            let mut note = NoteDraft::new(0, square_page(), [10., 10., 40., 30.], 14.).unwrap();
            if written {
                let mut entity = note.annotation().clone();
                entity.fields["text"] = json!("Written");
                entity.persisted_revision = -1;
                let id = entity.identity.id.clone();
                edits.push(entity).unwrap();
                note = NoteDraft::editing(edits.get(&id).unwrap()).unwrap();
            }
            note.text = "Still typing".into();
            note.grow_from(grows);
            let notes = NoteDrafts::from([("tab".into(), note)]);
            let record = encode(&edits, &notes, "book", 2).unwrap().unwrap();
            let recovered = decode(&record, &directory(), &manifest(), "tab", |_| {
                Some(square_page())
            })
            .unwrap();
            assert_eq!(recovered.entities.len(), usize::from(written));
            assert_eq!(recovered.notes["tab"].grows(), grows, "written: {written}");
        }
    }
}

#[test]
fn an_open_label_keeps_its_style_in_v3_and_bad_paint_cannot_lose_text() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    let mut note = NoteDraft::editing(edits.get("anno_t1").unwrap()).unwrap();
    note.text = "Still typing".into();
    note.restyle_label("fontSize", json!(22.));
    note.restyle_label("color", json!("#a1b2c3"));
    let notes = NoteDrafts::from([("tab".into(), note)]);
    let mut record = encode(&edits, &notes, "book", 2).unwrap().unwrap();
    let read = |record: &Value| {
        let recovered = decode(record, &directory(), &manifest(), "tab", |_| {
            Some(square_page())
        })
        .unwrap();
        assert!(recovered.entities.is_empty());
        let draft = &recovered.notes["tab"];
        assert_eq!(draft.text, "Still typing");
        draft.clone()
    };
    let draft = read(&record);
    assert_eq!(draft.label_field("fontSize"), Some(&json!(22.)));
    assert_eq!(draft.label_field("color"), Some(&json!("#a1b2c3")));
    assert!(draft.style_changed(edits.get("anno_t1").unwrap()));
    assert!(!edits.dirty());
    // Versions up to 25 December 2026 left the proposal unnamed on the entity.
    let mut older = record.clone();
    let payload = &mut older["annotationRecovery"]["payload"];
    payload["changedFields"] = json!({});
    payload["entities"][0]["identity"]
        .as_object_mut()
        .unwrap()
        .remove(DRAFT_COMMITTED);
    assert_eq!(read(&older).style, draft.style);
    let entity = &mut record["annotationRecovery"]["payload"]["entities"][0];
    entity["fontSize"] = json!(-1);
    entity["color"] = json!("invalid");
    entity["identity"][DRAFT_STYLE] = json!({"fontSize": -1, "color": "invalid"});
    assert!(read(&record).style.is_empty());
}

/// A one-pixel PNG.
pub(crate) fn tiny_png() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([200, 30, 30, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

/// M18: the record's `metadata`, in `workspaceMetadataRecoverySchema`'s shape, as the predecessor's
/// `captureRecovery` writes it into the payload.
fn electron_metadata() -> Value {
    json!({
        "bookmarks": {"revision": 4, "dirty": true, "items": [
            {"title": "Chapter", "pageIndex": 2, "namedDest": null, "bold": false, "italic": false,
             "color": null, "items": []}]},
        "pageLabels": {"revision": 4, "dirty": true, "ranges": [
            {"startPage": 1, "style": "r", "prefix": "", "startNumber": 1},
            {"startPage": 3, "style": "D", "prefix": "", "startNumber": 1}]},
        "openingPage": {"revision": 4, "dirty": true, "page": 3},
    })
}

#[test]
fn metadata_drafts_replay_their_parts_and_the_encoder_writes_them_back() {
    use crate::history::metadata::{LabelRange, Metadata, Opening};
    let mut record = electron();
    record["annotationRecovery"]["payload"]["metadata"] = electron_metadata();
    let recovered = decode(&record, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
    assert_eq!(
        recovered.metadata.opening,
        Some(Opening(Some(2))),
        "page 3, zero-based 2"
    );
    assert_eq!(
        recovered.metadata.bookmarks.as_ref().unwrap()[0]["title"],
        "Chapter"
    );
    assert_eq!(
        recovered.metadata.labels.as_ref().unwrap()[0],
        LabelRange {
            start_page: 1,
            style: Some("r".into()),
            prefix: String::new(),
            start_number: 1
        }
    );
    // A metadata-only record has no annotation entities and is still taken.
    let mut only = electron();
    only["annotationRecovery"]["payload"]["metadata"] = electron_metadata();
    only["annotationRecovery"]["payload"]["entities"] = json!([]);
    only["annotationRecovery"]["payload"]["changedFields"] = json!({});
    only["annotationRecovery"]["payload"]["drafts"] = json!([]);
    assert!(decode(&only, &directory(), &manifest(), "tab", |_| Some(page(0))).is_ok());
    // Recovered parts go over the read of the bytes, unsaved; the encoder keeps them.
    let mut edits = PilotEdit::new("book.pdf".into(), None);
    Arc::make_mut(&mut edits.history).recover_metadata(recovered.metadata.clone());
    edits.import_metadata(Metadata {
        labels: Some(crate::history::metadata::normalize(&[], 4)),
        bookmarks: Some(Vec::new()),
        opening: Some(Opening(None)),
    });
    assert!(edits.dirty() && edits.labels_dirty());
    let output = encode(&edits, &NoteDrafts::new(), "book", 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        output["annotationRecovery"]["payload"]["metadata"]["openingPage"]["page"],
        3
    );
    assert_eq!(
        output["annotationRecovery"]["payload"]["metadata"]["bookmarks"]["items"][0]["pageIndex"],
        2
    );
    assert_eq!(
        output["annotationRecovery"]["payload"]["metadata"]["pageLabels"]["ranges"][1]["startPage"],
        3
    );
    let replayed = decode(&output, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
    assert_eq!(replayed.metadata, recovered.metadata);
    // What a Save leaves of parts it could not write, for the revision it commits.
    let left = encode_waiting(recovered.metadata.clone(), 7, "book", 2);
    let replayed = decode(&left, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
    assert_eq!(replayed.metadata, recovered.metadata);
    assert!(replayed.entities.is_empty() && replayed.notes.is_empty());
    // Native versions up to 25 December 2026 wrote it beside the envelope.
    let mut beside = output;
    beside["metadata"] = beside["annotationRecovery"]["payload"]["metadata"].take();
    beside["annotationRecovery"]["payload"]["metadata"] = json!({});
    let replayed = decode(&beside, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
    assert_eq!(replayed.metadata, recovered.metadata);
}

#[test]
fn a_draft_leaves_out_the_metadata_nobody_changed_and_keeps_what_was_removed() {
    use crate::history::metadata::{Metadata, Opening, normalize};
    let read = Metadata {
        labels: Some(normalize(&[], 4)),
        bookmarks: Some(vec![
            json!({"title": "Chapter", "pageIndex": 2, "items": []}),
        ]),
        opening: Some(Opening(Some(1))),
    };
    let parts = |edits: &PilotEdit| {
        encode(edits, &NoteDrafts::new(), "book", 2)
            .unwrap()
            .map(|draft| draft["annotationRecovery"]["payload"]["metadata"].clone())
    };
    // After a restart on bytes a page change rewrote, nothing says what the saved file held.
    let mut edits = PilotEdit::new("book.pdf".into(), None);
    edits.unpublished = true;
    edits.import(Vec::new(), "2").unwrap();
    edits.import_metadata(read.clone());
    assert_eq!(parts(&edits), None);
    let without_bookmarks = Metadata {
        bookmarks: Some(Vec::new()),
        ..read.clone()
    };
    assert!(edits.set_metadata(without_bookmarks).unwrap());
    let kept = parts(&edits).unwrap();
    assert_eq!(kept.as_object().unwrap().len(), 1);
    assert_eq!(kept["bookmarks"]["items"], json!([]));
    let without_opening_page = Metadata {
        opening: Some(Opening(None)),
        ..read.clone()
    };
    assert!(edits.set_metadata(without_opening_page).unwrap());
    let kept = parts(&edits).unwrap();
    assert_eq!(kept.as_object().unwrap().len(), 1);
    assert_eq!(kept["openingPage"]["page"], Value::Null);
    assert!(edits.set_metadata(read).unwrap());
    assert_eq!(parts(&edits), None);
}

#[test]
fn a_metadata_part_out_of_its_schema_refuses_the_whole_record() {
    for (pointer, value) in [
        (
            "/annotationRecovery/payload/metadata/pageLabels/ranges/0/style",
            json!("X"),
        ),
        (
            "/annotationRecovery/payload/metadata/pageLabels/ranges/0/startPage",
            json!(0),
        ),
        (
            "/annotationRecovery/payload/metadata/openingPage/dirty",
            json!(false),
        ),
        (
            "/annotationRecovery/payload/metadata/openingPage/page",
            json!(0),
        ),
        (
            "/annotationRecovery/payload/metadata/bookmarks/items/0/title",
            json!(7),
        ),
        ("/annotationRecovery/payload/metadata/outline", json!([])),
    ] {
        let mut record = electron();
        record["annotationRecovery"]["payload"]["metadata"] = electron_metadata();
        match record.pointer_mut(pointer) {
            Some(slot) => *slot = value,
            None => record["annotationRecovery"]["payload"]["metadata"]["outline"] = value,
        }
        assert!(
            decode(&record, &directory(), &manifest(), "tab", |_| Some(page(0))).is_err(),
            "{pointer}"
        );
    }
}

/// A metadata record whose one bookmark carries `key: value`.
fn bookmarks_with(key: &str, value: Value) -> Value {
    let mut entry = json!({"title": "Chapter", "pageIndex": 0, "namedDest": null, "bold": false,
        "italic": false, "color": null, "items": []});
    entry[key] = value;
    json!({"bookmarks": {"revision": 4, "dirty": true, "items": [entry]}})
}

/// An action nested `depth` arrays deep, past the predecessor's ceiling of 64.
fn deep_action(depth: usize) -> Value {
    let mut value = json!(null);
    for _ in 0..depth {
        value = json!([value]);
    }
    json!({"dict": [["Next", value]]})
}

#[test]
fn valid_source_fields_stay_and_unknown_keys_go() {
    let mut record = electron();
    let mut metadata = bookmarks_with(
        "originalAction",
        json!({"dict": [["S", {"name": "URI"}], ["URI", {"literal": [104, 105]}], ["N", 2],
            ["R", {"real": 0.5}]]}),
    );
    let entry = &mut metadata["bookmarks"]["items"][0];
    entry["originalDestination"] = json!({"kind": "XYZ", "sourceTarget": {"num": 12, "gen": 0}, "coordinates": [null, 700, 0]});
    entry["originalNamedDest"] = json!({"hex": [65, 66]});
    entry["pageYRatio"] = json!(0.25);
    entry["pageIndex"] = json!(2.0);
    entry["stray"] = json!("dropped");
    metadata["openingPage"] = json!({"revision": 4, "dirty": true, "page": null});
    record["annotationRecovery"]["payload"]["metadata"] = metadata;
    let recovered = decode(&record, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
    let kept = &recovered.metadata.bookmarks.unwrap()[0];
    assert_eq!(
        kept["originalAction"]["dict"][1][1]["literal"],
        json!([104, 105])
    );
    assert_eq!(kept["originalDestination"]["sourceTarget"]["num"], 12);
    assert_eq!(kept["originalNamedDest"]["hex"], json!([65, 66]));
    assert!(
        kept.get("stray").is_none(),
        "an unknown key is not imported"
    );
    assert_eq!(
        recovered.metadata.opening,
        Some(crate::history::metadata::Opening(None)),
        "page: null is the default page"
    );
}

#[test]
fn a_turned_label_recovers_if_its_painted_frame_is_on_the_page() {
    let edits = PilotEdit::new("unused.pdf".into(), None);
    let page = page(0);
    let turned = crate::pilot_edit::geometry::label_page(page, 270);
    let displayed = Rect {
        left: 0.05,
        top: 0.05,
        width: 0.9,
        height: 0.12,
    };
    let mut draft = NoteDraft::label(0, displayed.label_in(turned, page), 12., 270);
    draft.text = "Turned".into();
    let notes = NoteDrafts::from([("tab".into(), draft)]);
    let mut output = encode(&edits, &notes, "book", 2).unwrap().unwrap();
    let read = decode(&output, &directory(), &manifest(), "claimed", |_| {
        Some(page)
    })
    .unwrap();
    assert_eq!(read.notes, notes);
    output["annotationRecovery"]["payload"]["drafts"][0]["geometry"]["left"] = (-1.).into();
    assert!(
        decode(&output, &directory(), &manifest(), "claimed", |_| Some(
            page
        ))
        .is_err()
    );
}

/// A second edit can be open before the first was ever written to PDF.
/// N5 records both values in one entity/editor pair owned by a Next tab.
#[test]
fn reopened_unsaved_notes_restore_the_commit_and_the_field_in_their_own_views() {
    let root = scratch("open-second-edit");
    let source = crate::whiteboard::create_whiteboard_file(&root).unwrap();
    let original = fs::read(&source).unwrap();
    let store = Store::open(&root.join("document-store")).unwrap();
    let page = PageBox {
        view_box: [
            0.,
            0.,
            crate::whiteboard::A4_PORTRAIT_WIDTH.into(),
            crate::whiteboard::A4_PORTRAIT_HEIGHT.into(),
        ],
        ..square_page()
    };
    let revision = crate::engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let mut sticky = NoteDraft::sticky(0, page, [38., 150.], "#ffc400").unwrap();
    sticky.text = "First note".into();
    edits.accept_sticky(sticky.clone()).unwrap();
    let label = NoteDraft::new(0, page, [12., 72., 178., 105.], 14.).unwrap();
    let mut row = (*label.base).clone();
    row.fields["text"] = json!("First label");
    edits.push(row).unwrap();
    let stroke = edits
        .ink(0, &[vec![[0.1, 0.1], [0.3, 0.3]]], "#123456", 2., 1.)
        .unwrap();
    let pending = |id, text: &str| {
        let mut draft = NoteDraft::editing(edits.get(id).unwrap()).unwrap();
        draft.text = text.into();
        draft
    };
    let notes = NoteDrafts::from([
        ("left".into(), pending(sticky.id(), "Second note")),
        ("right".into(), pending(label.id(), "Second label")),
    ]);
    let permit = Arc::new(());
    edits
        .clone()
        .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
        .unwrap();
    let id = edits.directory_id().unwrap();
    drop(edits);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let (mut restored, mut notes) =
        PilotEdit::recover(source.clone(), &store, directory, "left", |_| Some(page)).unwrap();
    restored.import(vec![], &revision).unwrap();
    assert_eq!(notes["left"].text, "Second note");
    assert_eq!(notes["right"].text, "Second label");
    assert_eq!(
        restored.get(sticky.id()).unwrap().fields["contents"],
        "First note"
    );
    assert_eq!(
        restored.get(label.id()).unwrap().fields["text"],
        "First label"
    );
    assert!(restored.get(&stroke).is_some());
    assert!(!restored.can_undo());
    restored
        .accept_sticky(notes.remove("left").unwrap())
        .unwrap();
    assert_eq!(
        restored.get(sticky.id()).unwrap().fields["contents"],
        "Second note"
    );
    assert!(restored.undo() && !restored.can_undo());
    assert_eq!(
        restored.get(sticky.id()).unwrap().fields["contents"],
        "First note"
    );
    // Cancel the other field and interrupt again. Both first versions remain.
    restored
        .clone()
        .store_drafts(&revision, &NoteDrafts::new(), &Arc::downgrade(&permit))
        .unwrap();
    drop(restored);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let (restored, notes) =
        PilotEdit::recover(source.clone(), &store, directory, "left", |_| Some(page)).unwrap();
    assert!(notes.is_empty());
    assert_eq!(
        restored.get(label.id()).unwrap().fields["text"],
        "First label"
    );
    assert_eq!(
        restored.get(sticky.id()).unwrap().fields["contents"],
        "First note"
    );
    assert!(restored.get(&stroke).is_some());
    assert_eq!(fs::read(&source).unwrap(), original);
    drop(restored);
    fs::remove_dir_all(root).unwrap();
}

/// Save gets the file's own bytes, before and after a restart: the engine writes the still picture of
/// an animated PNG (`an_animated_png_is_saved_as_its_still_picture` in `pdf-page-ops`).
#[test]
fn an_unsaved_animated_png_reopens_with_the_bytes_save_writes() {
    use base64::Engine as _;
    let control = [b"acTL".as_slice(), &[0, 0, 0, 1, 0, 0, 0, 0]].concat();
    let mut sum = flate2::Crc::new();
    sum.update(&control);
    let chunk = [
        &8_u32.to_be_bytes(),
        control.as_slice(),
        &sum.sum().to_be_bytes(),
    ]
    .concat();
    let mut animated = tiny_png();
    // After the signature and the header.
    animated.splice(33..33, chunk);

    let root = scratch("open-animated-png");
    let source = crate::whiteboard::create_whiteboard_file(&root).unwrap();
    let store = Store::open(&root.join("document-store")).unwrap();
    let revision = crate::engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let prepared = crate::pilot_edit::prepare_image(&animated).unwrap();
    let draft = PilotEdit::image_draft_from_prepared(0, square_page(), prepared, None);
    let id = edits.accept_image(draft).unwrap();
    let sent = |edits: &PilotEdit| {
        let picture = edits.get(&id).unwrap().clone();
        let payload = kinds::payload(&[picture], &[], &[square_page()]).unwrap();
        base64::engine::general_purpose::STANDARD
            .decode(payload["placedImages"][0]["bytesBase64"].as_str().unwrap())
            .unwrap()
    };
    assert_eq!(sent(&edits), animated);
    let permit = Arc::new(());
    edits
        .clone()
        .store_drafts(&revision, &NoteDrafts::new(), &Arc::downgrade(&permit))
        .unwrap();
    let directory = edits.directory_id().unwrap();
    drop(edits);
    let directory = DocumentDirectory::open(&store, &directory).unwrap();
    let (mut restored, _) = PilotEdit::recover(source.clone(), &store, directory, "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    restored.import(vec![], &revision).unwrap();
    assert_eq!(sent(&restored), animated);
    drop(restored);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn reopened_unsaved_bad_editor_keeps_the_committed_text_and_other_edits() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    let page = square_page();
    let mut note = NoteDraft::sticky(0, page, [38., 150.], "#ffc400").unwrap();
    note.text = "First note".into();
    edits.accept_sticky(note.clone()).unwrap();
    let mut draft = NoteDraft::editing(edits.get(note.id()).unwrap()).unwrap();
    draft.text = "Typing".into();
    let other = NoteDraft::new(0, page, [12., 72., 178., 105.], 14.).unwrap();
    let notes = NoteDrafts::from([("left".into(), draft), ("right".into(), other)]);
    for (key, bad) in [
        ("text", json!(false)),
        ("canonicalRevision", json!(44)),
        ("kind", json!("text-box")),
        ("ownerTabId", json!(" ")),
        (
            "geometry",
            json!({"left":0.1,"top":0.1,"width":0.3,"height":0.2}),
        ),
        ("generation", json!(MAX_SAFE + 1)),
    ] {
        let mut data = encode(&edits, &notes, "book", 2).unwrap().unwrap();
        data["annotationRecovery"]["payload"]["drafts"][0][key] = bad;
        let read = decode(&data, &directory(), &manifest(), "left", |_| Some(page)).unwrap();
        assert_eq!(read.entities, [edits.get(note.id()).unwrap().clone()]);
        assert_eq!(read.notes.len(), 1);
        assert_eq!(read.notes["right"].id(), notes["right"].id());
    }
}

#[test]
fn reopened_unsaved_label_keeps_its_first_style_when_the_draft_paint_is_invalid() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    let note = NoteDraft::new(0, square_page(), [12., 72., 178., 105.], 14.).unwrap();
    let mut label = (*note.base).clone();
    label.fields["text"] = json!("Before");
    edits.push(label.clone()).unwrap();
    let mut draft = NoteDraft::editing(&label).unwrap();
    draft.text = "After".into();
    draft.restyle_label("fontSize", json!(19.));
    draft.restyle_label("color", json!("#123456"));
    let mut data = encode(&edits, &[("tab".into(), draft)].into(), "book", 2)
        .unwrap()
        .unwrap();
    let read = |data: &Value| {
        let mut read = decode(data, &directory(), &manifest(), "tab", |_| {
            Some(square_page())
        })
        .unwrap();
        assert_eq!(read.entities, [label.clone()]);
        let draft = read.notes.remove("tab").unwrap();
        assert_eq!(draft.text, "After");
        draft
    };
    assert_eq!(read(&data).label_field("fontSize"), Some(&json!(19.)));
    let recorded = &data["annotationRecovery"]["payload"]["entities"][0];
    assert_eq!(recorded["fontSize"], 19.);
    assert_eq!(recorded["color"], "#123456");
    let style = &mut data["annotationRecovery"]["payload"]["drafts"][0]["style"];
    style["fontSize"] = json!(-1);
    assert_eq!(read(&data).label_field("fontSize"), Some(&json!(14.)));
    assert_eq!(read(&data).label_field("color"), Some(&json!("#123456")));
    data["annotationRecovery"]["payload"]["drafts"][0]["style"] = json!("malformed");
    assert!(read(&data).style.is_empty());
}

#[test]
fn reopening_a_changed_saved_label_restores_the_unsaved_revision_over_the_pdf() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    edits
        .update("anno_t1", Map::from_iter([("text".into(), json!("First"))]))
        .unwrap();
    let mut draft = NoteDraft::editing(edits.get("anno_t1").unwrap()).unwrap();
    draft.text = "Second".into();
    let data = encode(&edits, &[("tab".into(), draft)].into(), "book", 2)
        .unwrap()
        .unwrap();
    let read = decode(&data, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert_eq!(read.notes["tab"].text, "Second");
    let mut restored = PilotEdit::new("unused.pdf".into(), None);
    Arc::make_mut(&mut restored.history).recover(read.entities, read.changed_fields);
    restored.import(read_of_the_same_bytes(), "2").unwrap();
    assert_eq!(restored.get("anno_t1").unwrap().fields["text"], "First");
    assert!(restored.dirty());
    assert!(!restored.can_undo());
}

/// A saved label with one edit pending, whose reopened editor has a new colour and size.
#[test]
fn a_changed_saved_label_recovers_the_open_editors_colour_and_size() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    edits
        .update("anno_t1", Map::from_iter([("text".into(), json!("First"))]))
        .unwrap();
    let first = edits.get("anno_t1").unwrap().clone();
    let mut draft = NoteDraft::editing(&first).unwrap();
    draft.text = "Second".into();
    draft.restyle_label("fontSize", json!(19.));
    draft.restyle_label("color", json!("#123456"));
    let data = encode(&edits, &[("tab".into(), draft)].into(), "book", 2)
        .unwrap()
        .unwrap();
    let read = decode(&data, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    let note = &read.notes["tab"];
    assert_eq!(note.text, "Second");
    assert_eq!(note.label_field("fontSize"), Some(&json!(19.)));
    assert_eq!(note.label_field("color"), Some(&json!("#123456")));
    // Cancel returns to the first edit, without the proposal.
    for key in ["text", "fontSize", "color"] {
        assert_eq!(read.entities[0].fields[key], first.fields[key]);
        assert_eq!(note.base.fields[key], first.fields[key]);
    }
    assert_eq!(
        read.changed_fields["anno_t1"],
        BTreeSet::from(["text".to_owned()])
    );
    // The predecessor reads the pending colour and size on the entity, as its own commits.
    let payload = &data["annotationRecovery"]["payload"];
    assert_eq!(payload["entities"][0]["text"], "First");
    assert_eq!(payload["entities"][0]["fontSize"], 19.);
    assert_eq!(payload["entities"][0]["color"], "#123456");
    let named: Vec<String> =
        serde_json::from_value(payload["changedFields"]["anno_t1"].clone()).unwrap();
    assert_eq!(
        BTreeSet::from_iter(named),
        BTreeSet::from(["text".to_owned(), "fontSize".into(), "color".into()])
    );
    // Older builds refuse the whole record over an editor key they do not know.
    let editor = data["annotationRecovery"]["payload"]["drafts"][0]
        .as_object()
        .unwrap();
    let keys: BTreeSet<&str> = editor.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "annotationId",
            "canonicalRevision",
            "generation",
            "geometry",
            "kind",
            "ownerTabId",
            "text",
        ])
    );
}

/// Only the colour of a saved label is new: the predecessor writes on Save what the draft names as changed.
#[test]
fn a_style_only_change_of_a_saved_label_is_named_and_cancels_to_the_file() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    let saved = edits.get("anno_t1").unwrap().clone();
    let mut draft = NoteDraft::editing(&saved).unwrap();
    draft.restyle_label("color", json!("#123456"));
    let data = encode(&edits, &[("tab".into(), draft)].into(), "book", 2)
        .unwrap()
        .unwrap();
    let payload = &data["annotationRecovery"]["payload"];
    assert_eq!(payload["changedFields"], json!({"anno_t1": ["color"]}));
    assert_eq!(payload["entities"][0]["color"], "#123456");
    // The predecessor lowers the saved revision of a changed entity below its own.
    let shown = saved.persisted_revision + 1;
    assert_eq!(payload["entities"][0]["revision"], shown);
    assert_eq!(
        payload["entities"][0]["persistedRevision"],
        saved.persisted_revision
    );
    assert_eq!(payload["drafts"][0]["canonicalRevision"], shown);
    let back = decode(
        &rewritten_by_the_predecessor(&data),
        &directory(),
        &manifest(),
        "tab",
        |_| Some(square_page()),
    )
    .unwrap();
    assert_eq!(back.entities[0].fields["color"], "#123456");
    assert_eq!(back.notes["tab"].text, saved.fields["text"]);
    assert_eq!(
        back.notes["tab"].label_field("color"),
        Some(&json!("#123456"))
    );
    let read = decode(&data, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert!(read.entities.is_empty() && read.changed_fields.is_empty());
    assert_eq!(read.notes["tab"].base.revision, saved.revision);
    let note = &read.notes["tab"];
    assert_eq!(
        note.style,
        Map::from_iter([("color".into(), json!("#123456"))])
    );
    assert_eq!(note.base.fields["color"], saved.fields["color"]);
    // A record whose earlier style is damaged is refused, not replayed as if it were committed.
    for damaged in [
        json!({"fields": {"text": "x"}, "changes": []}),
        json!({"fields": {}, "changes": [1]}),
        json!("no"),
    ] {
        let mut data = data.clone();
        data["annotationRecovery"]["payload"]["entities"][0]["identity"][DRAFT_COMMITTED] = damaged;
        let read = decode(&data, &directory(), &manifest(), "tab", |_| {
            Some(square_page())
        });
        assert!(read.is_err());
    }
    for damaged in [json!(shown), json!(-1), json!("0"), Value::Null] {
        let mut data = data.clone();
        data["annotationRecovery"]["payload"]["entities"][0]["identity"][DRAFT_REVISION] = damaged;
        let read = decode(&data, &directory(), &manifest(), "tab", |_| {
            Some(square_page())
        });
        assert!(read.is_err());
    }
}

#[test]
fn unopened_style_on_saved_label_does_not_put_font_size_into_recovered_style_patch() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    let mut saved = read_of_the_same_bytes();
    let label = saved
        .iter_mut()
        .find(|e| e.identity.id == "anno_t1")
        .unwrap();
    label.fields["fontSize"] = json!(14.123456);
    edits.import(saved, "2").unwrap();

    // Open label without changing fontSize or color; encode + decode leaves style empty.
    let draft = NoteDraft::editing(edits.get("anno_t1").unwrap()).unwrap();
    let data = encode(&edits, &[("tab".into(), draft)].into(), "book", 2)
        .unwrap()
        .unwrap();
    let read = decode(&data, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    let recovered = &read.notes["tab"];
    assert!(recovered.style.is_empty());
    assert!(!recovered.has_local_changes());

    // Even if an older draft lacked `draftStyle`, committing against a file-rounded fontSize
    // produces no history edit and no Undo entry.
    let mut file_rounded = PilotEdit::new("unused.pdf".into(), None);
    let mut parsed = read_of_the_same_bytes();
    parsed
        .iter_mut()
        .find(|e| e.identity.id == "anno_t1")
        .unwrap()
        .fields["fontSize"] = json!(14.1235);
    file_rounded.import(parsed, "2").unwrap();
    let mut legacy_data = data;
    legacy_data["annotationRecovery"]["payload"]["entities"][0]["identity"]
        .as_object_mut()
        .unwrap()
        .remove(DRAFT_STYLE);
    let legacy_read = decode(&legacy_data, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    let mut legacy_draft = legacy_read.notes["tab"].clone();
    file_rounded.reconcile_recovered_note(&mut legacy_draft, square_page());
    assert!(!legacy_draft.style_changed(file_rounded.get("anno_t1").unwrap()));
    file_rounded
        .update("anno_t1", legacy_draft.style_snapshot())
        .unwrap();
    assert!(!file_rounded.dirty());
    assert!(!file_rounded.can_undo());
}

#[test]
fn one_point_move_on_a_14400_pt_page_records_changed_fields_in_v3_recovery() {
    let wide_page = PageBox {
        view_box: [0., 0., 14_400., 14_400.],
        rotation: 0,
        user_unit: 1.,
    };
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    assert!(edits.move_by("anno_t1", 1.0 / 14_400.0, 0.0).unwrap());
    assert!(edits.dirty());

    let data = encode(&edits, &NoteDrafts::new(), "book", 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        data["annotationRecovery"]["payload"]["changedFields"]["anno_t1"],
        json!(["rect"])
    );
    let read = decode(&data, &directory(), &manifest(), "tab", |_| Some(wide_page)).unwrap();
    assert_eq!(read.entities.len(), 1);
    assert_eq!(read.entities[0].identity.id, "anno_t1");
}

/// Stable commits FreeText colour and fontSize directly to `AnnotationStore` (`updateTextBox`)
/// even while the inline editor is open, so an Electron v3 draft holds `revision: 1`,
/// `changedFields: ["color", "fontSize"]`, and the open editor draft at `canonicalRevision: 1`.
#[test]
fn electron_reopened_saved_label_recovers_committed_style_and_open_text() {
    let mut record: Value =
        serde_json::from_str(include_str!("electron-m17-editors.json")).unwrap();
    record["annotationRecovery"]["workingCopyRef"] = json!(directory().join("document.pdf"));
    let payload = &mut record["annotationRecovery"]["payload"];
    let entities = payload["entities"].as_array_mut().unwrap();
    entities.retain(|e| e["identity"]["id"] != "anno_n1");
    let label = entities
        .iter_mut()
        .find(|e| e["identity"]["id"] == "anno_t1")
        .unwrap();
    label["revision"] = json!(1);
    label["color"] = json!("#a1b2c3");
    label["fontSize"] = json!(22);
    payload["changedFields"]["anno_t1"] = json!(["fontSize", "color"]);
    let drafts = payload["drafts"].as_array_mut().unwrap();
    drafts.retain(|d| d["annotationId"] == "anno_t1");
    drafts[0]["canonicalRevision"] = json!(1);
    drafts[0]["text"] = json!("box still typing");

    let read = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    let recovered_label = read
        .entities
        .iter()
        .find(|e| e.identity.id == "anno_t1")
        .expect("saved label's committed style change must replay into history");
    assert_eq!(recovered_label.fields["color"], "#a1b2c3");
    assert_eq!(recovered_label.fields["fontSize"], 22);
    assert_eq!(read.notes["tab"].text, "box still typing");

    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    Arc::make_mut(&mut edits.history).recover(read.entities, read.changed_fields);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    assert!(edits.dirty());
    let live = edits.get("anno_t1").unwrap();
    assert_eq!(live.fields["color"], "#a1b2c3");
    assert_eq!(live.fields["fontSize"], 22);
    assert_eq!(live.fields["text"], "box");
}

#[test]
fn deleted_saved_hosts_keep_their_drafts_in_old_and_new_records() {
    let mut seed = read_of_the_same_bytes();
    seed.iter_mut()
        .find(|e| e.identity.id == "anno_u1")
        .unwrap()
        .fields
        .insert("subtype".into(), json!("Highlight"));
    for id in ["anno_n1", "anno_t1", "anno_u1"] {
        let mut edits = PilotEdit::new("unused.pdf".into(), None);
        edits.import(seed.clone(), "2").unwrap();
        let baseline = edits.get(id).unwrap().clone();
        let mut draft = NoteDraft::editing(&baseline).unwrap();
        draft.text = "Keep typed text".into();
        if id == "anno_t1" {
            draft.restyle_label("fontSize", json!(18.));
            draft.grow_from(kinds::bounds(&baseline));
        }
        let notes = NoteDrafts::from([("left".into(), draft.clone())]);
        edits.remove(id).unwrap();
        let record = encode(&edits, &notes, "book", 2).unwrap().unwrap();
        assert_eq!(record["annotationRecovery"]["payload"]["drafts"], json!([]));
        for legacy in [false, true] {
            let mut value = record.clone();
            if legacy {
                let payload = &mut value["annotationRecovery"]["payload"];
                let identity = payload["entities"][0]["identity"].as_object_mut().unwrap();
                identity.remove("draftDetached");
                let folded = identity.remove(DRAFT_EDITOR).unwrap();
                payload["drafts"] = json!([folded["draft"]]);
                payload["drafts"][0]["canonicalRevision"] = json!(baseline.revision);
            }
            let read = decode(&value, &directory(), &manifest(), "left", |_| {
                Some(square_page())
            })
            .unwrap();
            assert_eq!(read.entities.len(), 1, "{id}, legacy={legacy}");
            assert!(read.entities[0].deleted);
            assert_eq!(read.entities[0].identity.id, id);
            let retained = &read.notes["left"];
            assert_eq!(retained.text, draft.text);
            assert_eq!(retained.id(), id);
            assert!(retained.has_local_changes());
            if id == "anno_t1" {
                assert_eq!(retained.label_field("fontSize"), Some(&json!(18.)));
                assert_eq!(retained.grows(), draft.grows());
            }
            let mut recovered = PilotEdit::new("unused.pdf".into(), None);
            recovered.baseline = crate::pilot_edit::Baseline::Recovering;
            Arc::make_mut(&mut recovered.history).recover(read.entities, read.changed_fields);
            recovered.import(seed.clone(), "2").unwrap();
            assert!(recovered.get(id).is_none());
            // Finishing the editor does what it does without a crash: a note is written again,
            // a comment waits for its markup.
            for edits in [&mut edits.clone(), &mut recovered] {
                match id {
                    "anno_n1" => {
                        edits.accept_sticky(retained.clone()).unwrap();
                        assert_eq!(edits.get(id).unwrap().fields["contents"], draft.text);
                    }
                    "anno_u1" => {
                        assert!(edits.accept_sticky(retained.clone()).is_err());
                        assert!(edits.get(id).is_none());
                    }
                    _ => {}
                }
            }
        }
    }
}

#[test]
fn deleted_hosts_without_pending_tombstones_are_editor_only() {
    let mut original = PilotEdit::new("unused.pdf".into(), None);
    original.import(read_of_the_same_bytes(), "2").unwrap();
    let mut saved = NoteDraft::editing(original.get("anno_n1").unwrap()).unwrap();
    saved.text = "Saved-host draft".into();
    let mut fresh = NoteDraft::sticky(0, square_page(), [38., 150.], "#ffc400").unwrap();
    fresh.text = "First".into();
    let fresh_id = fresh.id().to_owned();
    original.accept_sticky(fresh).unwrap();
    let mut fresh = NoteDraft::editing(original.get(&fresh_id).unwrap()).unwrap();
    fresh.text = "Fresh-host draft".into();
    original.remove(&fresh_id).unwrap();
    let mut next = PilotEdit::new("unused.pdf".into(), None);
    next.import(vec![], "2").unwrap();
    for (edits, draft) in [(&next, saved), (&original, fresh)] {
        let notes = NoteDrafts::from([("left".into(), draft.clone())]);
        let record = encode(edits, &notes, "book", 2).unwrap().unwrap();
        let read = decode(&record, &directory(), &manifest(), "left", |_| {
            Some(square_page())
        })
        .unwrap();
        assert!(
            read.entities.is_empty(),
            "a removed host must not reappear in history"
        );
        assert_eq!(read.notes["left"].text, draft.text);
        assert!(read.notes["left"].has_local_changes());
        assert_eq!(
            record["annotationRecovery"]["payload"]["entities"][0]["identity"]["draftDetached"],
            true
        );
        assert_eq!(
            record["annotationRecovery"]["payload"]["changedFields"],
            json!({})
        );
    }
}
