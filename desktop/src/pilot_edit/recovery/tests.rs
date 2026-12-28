use super::*;
use crate::{
    history::annotations::Identity,
    pilot_edit::{Binding, Settled, kinds},
    store::{
        Store, directory::DocumentDirectory, installed::left_out, manifest::Revision,
        testing::scratch,
    },
};
use std::{fs, sync::Arc};

fn only<'a>(notes: &'a NoteDrafts, tab: &'a str) -> &'a NoteDraft {
    let mut matches = notes.for_tab(tab);
    let note = matches.next().unwrap();
    assert!(matches.next().is_none());
    note
}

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
fn a_review_draft_follows_its_page_and_keeps_other_work_when_one_entry_is_damaged() {
    use crate::{
        history::pages::PageMap,
        ocr::review::{Choice, Draft, Page},
    };
    let mut edits = PilotEdit::new("book.pdf".into(), None);
    let mut original = Page {
        number: 1,
        text: "first".into(),
        incomplete: false,
        layout: None,
        word_map: None,
        digest: "reading".into(),
    };
    let mut draft = Draft::new(&original);
    draft.edit(0, "revised".into(), Choice::Auto);
    edits.review.put(&original, draft);
    edits
        .review
        .moved(Some(&PageMap::reorder(&[1, 0]).unwrap()), None);
    let mut record = encode(&edits, &NoteDrafts::new(), "book", 2)
        .unwrap()
        .unwrap();
    let read = |record: &Value| {
        decode(record, &directory(), &manifest(), "tab", |_| Some(page(90))).unwrap()
    };
    let clean = read(&record);
    assert!(!clean.unread);
    assert!(clean.review.applicable(&original).is_none());
    original.number = 2;
    assert_eq!(clean.review.get(&original).paragraphs[0].text, "revised");
    record["annotationRecovery"]["payload"]["textReview"]
        .as_array_mut()
        .unwrap()
        .push(json!({"source":null}));
    let partial = read(&record);
    assert!(partial.unread);
    assert_eq!(partial.review.get(&original).paragraphs[0].text, "revised");
    edits
        .review
        .applied(&original, || panic!("no paragraph direction to carry"))
        .unwrap();
    assert!(
        encode(&edits, &NoteDrafts::new(), "book", 2)
            .unwrap()
            .is_none()
    );
}

/// A deleted page is part of file Undo, not a draft for the page that moves into its place.
#[test]
fn review_after_deletion_restores_only_surviving_pages_on_restart() {
    use crate::{
        history::pages::PageMap,
        ocr::review::{Choice, Draft, Page},
    };

    let first = Page {
        number: 1,
        text: "same".into(),
        incomplete: false,
        layout: None,
        word_map: None,
        digest: "same".into(),
    };
    let second = Page {
        number: 2,
        ..first.clone()
    };
    let mut edits = PilotEdit::new("book.pdf".into(), None);
    for (original, text) in [(&first, "removed"), (&second, "survived")] {
        let mut draft = Draft::new(original);
        draft.edit(0, text.into(), Choice::Auto);
        edits.review.put(original, draft);
    }
    let delete = PageMap::delete(2, &[0]).unwrap();
    edits.review.moved(Some(&delete), Some(1));
    let record = encode(&edits, &NoteDrafts::new(), "book", 2)
        .unwrap()
        .unwrap();
    let found = decode(&record, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
    assert_eq!(found.review.get(&first).paragraphs[0].text, "survived");
    assert!(found.review.applicable(&second).is_none());
    assert_eq!(found.review.records().len(), 1);
    // A running session can undo the deletion and recover both drafts.
    edits.review.moved(Some(&delete.invert()), Some(1));
    assert_eq!(edits.review.get(&first).paragraphs[0].text, "removed");
    assert_eq!(edits.review.get(&second).paragraphs[0].text, "survived");
}

/// Exercise the adoption, publication and recovery boundary with a prepared worker result.
/// The real engine's word replacement is checked separately in process_tests.
#[test]
fn applying_one_page_and_saving_keeps_its_direction_and_the_other_review() {
    use crate::ocr::{
        catalog::Read,
        review::{Choice, Draft, Page},
    };

    let root = scratch("review-apply-save");
    let source = root.join("book.pdf");
    let candidate = root.join("corrected.pdf");
    fs::write(&source, b"%PDF-1.7\n% original\n%%EOF\n").unwrap();
    fs::write(&candidate, b"%PDF-1.7\n% correction\n%%EOF\n").unwrap();
    let store = Store::open(&root.join("document-store")).unwrap();
    let revision = crate::engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let first = Page {
        number: 1,
        text: "word".into(),
        incomplete: false,
        layout: None,
        word_map: None,
        digest: "a".into(),
    };
    let second = Page {
        number: 2,
        ..first.clone()
    };
    let updated = Page {
        text: "words".into(),
        digest: "b".into(),
        ..first.clone()
    };
    for (original, text, choice) in [
        (&first, "words", Choice::Rtl),
        (&second, "other", Choice::Auto),
    ] {
        let mut draft = Draft::new(original);
        draft.edit(0, text.into(), choice);
        edits.review.put(original, draft);
    }
    let notes = NoteDrafts::new();
    let basis = edits.ocr_basis().unwrap();
    edits
        .review
        .applied(&first, || Ok(Read::Page(updated.clone())))
        .unwrap();
    let adopted = edits
        .adopt_ocr(&basis, &revision, &candidate, &notes, &|| false)
        .unwrap();
    edits.ocr_adopted(adopted);
    let id = edits.directory_id().unwrap();
    // Another answer from the same read can no longer change the stored pages.
    assert_eq!(
        edits
            .adopt_ocr(&basis, &revision, &candidate, &notes, &|| false)
            .unwrap_err()
            .code,
        "revision"
    );
    edits.save(None, &revision, &[page(0); 2]).unwrap();
    assert_eq!(fs::read(&source).unwrap(), fs::read(&candidate).unwrap());
    drop(edits);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let (found, _) =
        PilotEdit::recover(source, &store, directory, "tab", |_| Some(page(0))).unwrap();
    let carried = found.review.applicable(&updated).unwrap();
    assert_eq!(carried.paragraphs[0].direction, Choice::Rtl);
    assert_eq!(carried.paragraphs[0].source, carried.paragraphs[0].text);
    assert!(found.review.applicable(&first).is_none());
    assert_eq!(found.review.get(&second).paragraphs[0].text, "other");
    assert!(!found.dirty());
    drop(found);
    fs::remove_dir_all(root).unwrap();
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
    // An editor out of its schema still gives its text.
    let read = decode(&output, &directory(), &manifest(), "claimed", |_| {
        Some(page(0))
    })
    .unwrap();
    assert!(read.unread);
    assert_eq!(read.entities, [edits.live().next().unwrap().clone()]);
    assert_eq!(only(&read.notes, "tab").text, "draft comment");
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
    assert_eq!(only(&read.notes, "tab").text, "Still typing");
    assert!(only(&read.notes, "tab").markup_comment());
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
    assert_eq!(only(&read.notes, "tab").text, "Typed over it");
    assert!(only(&read.notes, "tab").has_local_changes());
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
    let note = only(&read.notes, "claimed");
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
    for (tab, draft) in notes.iter() {
        assert_eq!(
            restored
                .for_tab(tab)
                .find(|n| n.id() == draft.id())
                .unwrap()
                .text,
            draft.text
        );
        assert_eq!(
            restored
                .for_tab(tab)
                .find(|n| n.id() == draft.id())
                .unwrap()
                .base
                .identity,
            draft.base.identity
        );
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
fn a_draft_of_another_document_revision_or_version_is_refused() {
    for (pointer, replacement) in [
        ("/workingByteRevision", json!("1")),
        ("/workingCopyRef", json!(directory().join("wrong.pdf"))),
        ("/workingCopyRef", Value::Null),
        ("/documentInstanceId", json!("")),
        ("/annotationMutationGeneration", json!(0)),
        ("/payload/version", json!(4)),
        ("/payload/entities", json!({})),
    ] {
        let mut record = electron();
        *record["annotationRecovery"].pointer_mut(pointer).unwrap() = replacement;
        assert!(
            decode(&record, &directory(), &manifest(), "tab", |_| Some(page(0))).is_err(),
            "{pointer}"
        );
    }
}

/// The highlight and the label being typed are independent: a fault in one never costs the other.
#[test]
fn an_entry_that_cannot_be_read_leaves_the_others() {
    let typed = "Untouched ܫܠܳܡܳܐ հայերեն";
    for (pointer, replacement, entities, note, unread) in [
        (
            "/payload/metadata",
            json!({"bookmarks":[]}),
            vec!["new-mark"],
            true,
            true,
        ),
        (
            "/payload/changedFields/new-label",
            json!(["text"]),
            vec!["new-mark"],
            true,
            true,
        ),
        // The predecessor compares these digests only between its own reads.
        (
            "/payload/heldFields",
            json!({"new-mark":{"color":"unknown"}}),
            vec!["new-mark"],
            true,
            false,
        ),
        (
            "/payload/entities/1/identity/id",
            json!("new-label"),
            vec![],
            true,
            true,
        ),
        (
            "/payload/entities/1/kind",
            json!("placed-image"),
            vec![],
            true,
            true,
        ),
        (
            "/payload/entities/1/quadPoints/0/width",
            json!(-0.1),
            vec![],
            true,
            true,
        ),
        (
            "/payload/entities/1/color",
            json!("#foo123"),
            vec![],
            true,
            true,
        ),
        (
            "/payload/entities/1/subtype",
            json!("Bold"),
            vec![],
            true,
            true,
        ),
        (
            "/payload/entities/1/pageIndex",
            json!(1),
            vec![],
            true,
            true,
        ),
        (
            "/payload/entities/0/rect/width",
            json!(0),
            vec!["new-mark"],
            false,
            true,
        ),
        (
            "/payload/drafts/0/geometry/top",
            json!(1.2),
            vec!["new-mark"],
            true,
            true,
        ),
        (
            "/payload/drafts/0/canonicalRevision",
            json!(1),
            vec!["new-mark"],
            true,
            true,
        ),
        (
            "/payload/drafts/0/generation",
            json!(MAX_SAFE + 1),
            vec!["new-mark"],
            true,
            true,
        ),
    ] {
        let mut record = electron();
        *record["annotationRecovery"].pointer_mut(pointer).unwrap() = replacement;
        let read = decode(&record, &directory(), &manifest(), "tab", |n| {
            (n == 0).then(|| page(0))
        })
        .unwrap();
        let ids: Vec<&str> = read
            .entities
            .iter()
            .map(|entity| entity.identity.id.as_str())
            .collect();
        assert_eq!(ids, entities, "{pointer}");
        assert_eq!(
            read.notes
                .for_tab("tab")
                .next()
                .map(|note| note.text.as_str()),
            note.then_some(typed),
            "{pointer}"
        );
        assert_eq!(read.unread, unread, "{pointer}");
        assert!(read.late.is_empty(), "{pointer}");
    }
}

/// Records of the released app whose shape this app used to refuse as a whole.
#[test]
fn a_new_label_opened_again_keeps_its_accepted_and_its_typed_text() {
    let mut record = electron();
    let payload = &mut record["annotationRecovery"]["payload"];
    payload["entities"][0]["text"] = json!("Accepted");
    payload["entities"][0]["revision"] = json!(1);
    payload["drafts"][0]["canonicalRevision"] = json!(1);
    let check = |record: &Value| {
        let read = decode(record, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
        assert!(!read.unread);
        let mut entities = read.entities.iter();
        let label = entities
            .find(|entity| entity.kind == Kind::TextBox)
            .unwrap();
        assert_eq!(label.identity.id, "new-label");
        assert_eq!(label.fields["text"], "Accepted");
        assert_eq!(read.entities.len(), 2);
        assert_eq!(only(&read.notes, "tab").id(), "new-label");
        assert_eq!(only(&read.notes, "tab").text, "Untouched ܫܠܳܡܳܐ հայերեն");
        read
    };
    let read = check(&record);
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    Arc::make_mut(&mut edits.history).recover(read.entities, read.changed_fields);
    let output = encode(&edits, &read.notes, "book", 2).unwrap().unwrap();
    check(&output);
    check(&rewritten_by_the_predecessor(&output));
}

fn recover_notes(edits: &PilotEdit, parsed: Vec<Entity>) -> PilotEdit {
    let record = encode(edits, &NoteDrafts::new(), "book", 2)
        .unwrap()
        .unwrap();
    let read = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    let mut restored = PilotEdit::new("unused.pdf".into(), None);
    restored.baseline = crate::pilot_edit::Baseline::Recovering;
    Arc::make_mut(&mut restored.history).recover(read.entities, read.changed_fields);
    restored
        .import_with_pages(parsed, "2", &[square_page(); 2])
        .unwrap();
    restored
}

#[test]
fn recovered_note_updates_its_own_object_once() {
    let note = read_of_the_same_bytes().remove(0);
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(vec![note.clone()], "2").unwrap();
    edits
        .update(
            &note.identity.id,
            Map::from_iter([("contents".into(), json!("edited"))]),
        )
        .unwrap();
    let restored = recover_notes(&edits, vec![note]);
    assert_eq!(restored.live().count(), 1);
    let note = restored.live().next().unwrap();
    assert_eq!(note.fields["contents"], "edited");
    assert_eq!(note.identity.pdf_ref.as_deref(), Some("5 0 R"));
    assert!(note.is_dirty());
}

#[test]
fn recovered_note_needs_its_page_and_object_even_when_the_name_matches() {
    let original = read_of_the_same_bytes().remove(0);
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(vec![original.clone()], "2").unwrap();
    edits
        .update(
            &original.identity.id,
            Map::from_iter([("contents".into(), json!("local"))]),
        )
        .unwrap();
    for (page, reference) in [(1, "5 0 R"), (0, "5 1 R")] {
        let mut other = original.clone();
        other.page_index = page;
        other.identity.pdf_ref = Some(reference.into());
        let mut later = other.clone();
        later.identity.id = format!("pdf:{page}:0");
        later.identity.pdf_ref = Some("9 0 R".into());
        let restored = recover_notes(&edits, vec![other, later]);
        assert_eq!(restored.live().count(), 3);
        let pending: Vec<_> = restored.pending().collect();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].fields["contents"], "local");
        assert!(pending[0].identity.pdf_ref.is_none());
        assert!(restored.live().any(|note| {
            note.identity.pdf_ref.as_deref() == Some(reference)
                && note.page_index == page
                && note.fields["contents"] == "hello note"
        }));
    }
}

#[test]
fn undoing_a_saved_note_deletion_never_claims_its_namesake_on_another_page() {
    for edit_survivor in [false, true] {
        let first = read_of_the_same_bytes().remove(0);
        let mut second = first.clone();
        second.page_index = 1;
        second.identity = Identity {
            id: "minted".into(),
            pdf_ref: Some("6 0 R".into()),
        };
        second.fields.insert("contents".into(), json!("second"));
        let name = first.identity.id.clone();
        let mut edits = PilotEdit::new("unused.pdf".into(), None);
        edits.import(vec![first, second.clone()], "1").unwrap();
        edits.remove(&name).unwrap();
        let history = Arc::make_mut(&mut edits.history);
        let save = history.begin_save(None);
        history.settle(save, Settled::Published(&[])).unwrap();
        assert!(edits.undo());
        if edit_survivor {
            edits
                .update(
                    "minted",
                    Map::from_iter([("contents".into(), json!("also edited"))]),
                )
                .unwrap();
        }
        // The remaining note is now the first occurrence of the shared PDF name.
        second.identity.id = name;
        let restored = recover_notes(&edits, vec![second]);
        assert_eq!(restored.live().count(), 2);
        let first = restored.live().find(|note| note.page_index == 0).unwrap();
        assert_eq!(first.fields["contents"], "hello note");
        assert!(first.is_dirty() && first.identity.pdf_ref.is_none());
        let second = restored.live().find(|note| note.page_index == 1).unwrap();
        assert_eq!(second.identity.pdf_ref.as_deref(), Some("6 0 R"));
        assert_eq!(
            second.fields["contents"],
            if edit_survivor {
                "also edited"
            } else {
                "second"
            }
        );
        assert_eq!(second.is_dirty(), edit_survivor);
    }
}

/// A change made while a Save was under way: the predecessor's next read sets its saved revision to -1.
#[test]
fn a_change_that_raced_with_a_save_binds_to_the_read_of_the_bytes() {
    let mut record = electron_m17();
    let entities = &mut record["annotationRecovery"]["payload"]["entities"];
    for entity in entities.as_array_mut().unwrap() {
        entity["persistedRevision"] = json!(-1);
    }
    let read = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert!(!read.unread);
    assert_eq!(read.entities.len(), 8);
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    Arc::make_mut(&mut edits.history).recover(read.entities, read.changed_fields);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    let note = edits.get("anno_n1").unwrap();
    assert_eq!(note.fields["contents"], "ܫܠܡܐ edited");
    assert_eq!(note.identity.pdf_ref.as_deref(), Some("5 0 R"));
    assert_eq!(
        edits.removed().collect::<Vec<_>>(),
        vec![(0, "17R".to_owned())]
    );
    let output = encode(&edits, &NoteDrafts::new(), "book", 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        output["annotationRecovery"]["payload"]["changedFields"],
        record["annotationRecovery"]["payload"]["changedFields"]
    );
}

/// The predecessor lets several notes be typed in at once and names no tab for them.
#[test]
fn every_note_open_in_the_predecessor_comes_back() {
    let edits = PilotEdit::new("unused.pdf".into(), None);
    let notes: NoteDrafts = ["One", "Two", "Three"]
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            let at = [30. + 40. * index as f64, 150.];
            let mut note = NoteDraft::sticky(0, square_page(), at, "#ffc400").unwrap();
            note.text = text.into();
            (format!("tab-{index}"), note)
        })
        .collect();
    let mut record =
        rewritten_by_the_predecessor(&encode(&edits, &notes, "book", 2).unwrap().unwrap());
    for draft in record["annotationRecovery"]["payload"]["drafts"]
        .as_array_mut()
        .unwrap()
    {
        draft.as_object_mut().unwrap().remove("ownerTabId");
    }
    let read = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert!(!read.unread);
    assert!(read.late.is_empty());
    let mut texts: Vec<_> = read
        .notes
        .for_tab("tab")
        .map(|note| note.text.clone())
        .collect();
    texts.sort();
    assert_eq!(texts, ["One", "Three", "Two"]);
}

#[test]
fn orphan_notes_all_open_in_the_claiming_tab() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    let note = |text: &str| {
        let mut note = NoteDraft::sticky(0, square_page(), [38., 150.], "#ffc400").unwrap();
        note.text = text.into();
        note
    };
    let mut notes = NoteDrafts::from([
        ("gone".into(), note("First")),
        ("lost".into(), note("Second")),
        ("tab".into(), note("Third")),
    ]);
    edits.seat_notes(&mut notes, "tab", &[&"tab".to_owned()]);
    assert_eq!(
        notes
            .for_tab("tab")
            .map(|n| n.text.as_str())
            .collect::<Vec<_>>(),
        ["First", "Second", "Third"]
    );
    assert!(!edits.dirty());

    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    let mut notes = NoteDrafts::from([
        ("other".into(), note("Its own")),
        ("gone".into(), note("First")),
    ]);
    edits.seat_notes(&mut notes, "tab", &[&"tab".to_owned(), &"other".to_owned()]);
    assert_eq!(only(&notes, "other").text, "Its own");
    assert_eq!(only(&notes, "tab").text, "First");
    assert!(!edits.dirty());
}

const NEW: [&str; 4] = ["new-squiggly", "new-note", "new-arrow", "new-ink"];

/// The real draft, captured over an earlier read than `bytes`, on them.
fn on_a_later_read(mut record: Value, bytes: Vec<Entity>) -> PilotEdit {
    record["annotationRecovery"]["payload"]["annotationReadRevision"] = json!("1");
    let read = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert!(read.unread, "a place may be of another page order");
    assert!(read.entities.is_empty() && read.notes.is_empty());
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.late = read.late;
    edits.import(bytes, "2").unwrap();
    edits
}

/// Captured over an earlier read than the working bytes, for example before a page change finished.
#[test]
fn a_draft_of_an_earlier_read_goes_onto_the_annotations_it_was_made_on() {
    for page in [0, 3] {
        let mut bytes = read_of_the_same_bytes();
        for held in &mut bytes {
            held.page_index = page;
        }
        let edits = on_a_later_read(electron_m17(), bytes);
        let note = edits.get("anno_n1").unwrap();
        assert_eq!(note.fields["contents"], "ܫܠܡܐ edited");
        // The record does not tell whether the page was turned: moves and new annotations stay out.
        for (id, field) in [("anno_n1", "position"), ("evb-shape:anno_s1", "rect")] {
            let bytes = read_of_the_same_bytes();
            let held = bytes.iter().find(|held| held.identity.id == id).unwrap();
            assert_eq!(edits.get(id).unwrap().fields[field], held.fields[field]);
        }
        assert!(NEW.iter().all(|id| edits.get(id).is_none()));
        assert_eq!(edits.get("anno_u1").unwrap().fields["color"], "#aa0000");
        assert_eq!(
            edits.removed().collect::<Vec<_>>(),
            vec![(page, "17R".to_owned())]
        );
    }
}

/// The note keeps its moment of creation, which is no proof: many programs write whole seconds.
#[test]
fn a_draft_changes_nothing_that_stands_elsewhere_now() {
    let mut bytes = read_of_the_same_bytes();
    for held in &mut bytes {
        for key in ["position", "rect"] {
            if let Some(place) = held.fields.get_mut(key) {
                place["left"] = json!(0.05);
            }
        }
        if let Some(quads) = held.fields.get_mut("quadPoints") {
            quads[0]["left"] = json!(0.05);
        }
    }
    let edits = on_a_later_read(electron_m17(), bytes);
    assert!(!edits.dirty());
    assert!(NEW.iter().all(|id| edits.get(id).is_none()));
}

#[test]
fn a_draft_of_an_earlier_read_without_proof_changes_nothing() {
    let mut record = electron_m17();
    let payload = &mut record["annotationRecovery"]["payload"];
    payload.as_object_mut().unwrap().remove("heldFields");
    // The deletion of the ink needs no digest, as the draft holds the whole drawing.
    payload["entities"].as_array_mut().unwrap().remove(2);
    payload["changedFields"]
        .as_object_mut()
        .unwrap()
        .remove("evb-shape:anno_ink");
    let edits = on_a_later_read(record, read_of_the_same_bytes());
    assert!(!edits.dirty());
    assert_eq!(edits.live().count(), read_of_the_same_bytes().len());
}

/// Without `/NM` an annotation is named by its object, and a page operation gives objects new numbers.
#[test]
fn a_draft_never_reaches_the_twin_that_took_its_number() {
    let bytes = read_of_the_same_bytes();
    let underline = bytes.iter().find(|held| held.identity.id == "anno_u1");
    let twin = |object: u32, page: u32, left: f64, created: u64| {
        let mut twin = underline.unwrap().clone();
        twin.identity.id = format!("pdf:{object}:0");
        twin.identity.pdf_ref = Some(format!("{object} 0 R"));
        twin.page_index = page;
        twin.fields.insert("createdAt".into(), json!(created));
        twin.fields["quadPoints"][0]["left"] = json!(left);
        twin
    };
    // The second twin by its page, its place and the moment both were created.
    for (page, left, created) in [(0, 0.6, 0), (1, 0.1, 0), (0, 0.6, 1_780_000_000_000)] {
        for deleted in [false, true] {
            let case = format!("page {page}, left {left}, created {created}, deleted {deleted}");
            let mut record = electron_m17();
            let payload = &mut record["annotationRecovery"]["payload"];
            let mut draft = payload["entities"][3].clone();
            draft["identity"] = json!({"id": "pdf:19:0", "pdfRef": "19 0 R"});
            draft["createdAt"] = json!(created);
            if deleted {
                draft["deleted"] = json!(true);
                draft["color"] = json!("#00aa00");
            }
            let changed = if deleted { "deleted" } else { "color" };
            payload["entities"] = json!([draft, payload["entities"][5]]);
            payload["changedFields"] = json!({
                "pdf:19:0": [changed],
                "new-note": payload["changedFields"]["new-note"],
            });
            payload["heldFields"] = json!({"pdf:19:0": payload["heldFields"]["anno_u1"]});
            let swapped = vec![twin(19, page, left, created), twin(20, 0, 0.1, created)];
            let edits = on_a_later_read(record.clone(), swapped);
            assert!(!edits.dirty(), "{case}");
            assert_eq!(edits.live().count(), 2, "{case}");
            if page == 0 {
                // The twin alone is not taken for the one that is gone.
                let alone = vec![twin(19, page, left, created)];
                assert!(!on_a_later_read(record.clone(), alone).dirty(), "{case}");
                // Where the numbers stayed, the same draft arrives.
                let kept = vec![twin(19, 0, 0.1, created), twin(20, page, left, created)];
                let edits = on_a_later_read(record, kept);
                assert!(edits.dirty(), "{case}");
                assert_eq!(edits.live().count(), if deleted { 1 } else { 2 }, "{case}");
            }
        }
    }
}

#[test]
fn the_digests_of_the_predecessor_are_those_of_the_bytes() {
    let record = electron_m17();
    let digests = &record["annotationRecovery"]["payload"]["heldFields"];
    let bytes = read_of_the_same_bytes();
    for (id, field) in [
        ("anno_n1", "contents"),
        ("anno_n1", "position"),
        ("evb-shape:anno_s1", "rect"),
        ("anno_u1", "color"),
    ] {
        let entity = bytes.iter().find(|held| held.identity.id == id).unwrap();
        let digest = held::digest(&held::canonical(entity, field));
        assert_eq!(digests[id][field], digest, "{id} {field}");
    }
}

/// A record this app refuses as a whole costs nothing: the stored draft stays as it was.
#[test]
fn a_record_refused_as_a_whole_keeps_its_source() {
    let root = scratch("refused-drafts");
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
        ("/annotationRecovery/payload/version", json!(99)),
        ("/annotationRecovery/workingByteRevision", json!("77")),
        ("/annotationRecovery/payload/entities", json!("none")),
    ] {
        let mut record = electron_m17();
        record["annotationRecovery"]["workingCopyRef"] = Value::Null;
        record["annotationRecovery"]["documentInstanceId"] = json!("book");
        record["annotationRecovery"]["workingByteRevision"] = json!("1");
        record["annotationRecovery"]["payload"]["annotationReadRevision"] = json!("1");
        *record.pointer_mut(pointer).unwrap() = value;
        let expected = document.snapshot().current.as_ref().map(|c| c.id);
        document
            .set_drafts(
                expected,
                Some(record),
                crate::store::directory::DraftGuard::default(),
            )
            .unwrap();
        let path = document.path(document.snapshot().drafts.as_deref().unwrap());
        let held = fs::read(&path).unwrap();
        drop(document);
        let reopened = DocumentDirectory::open(&store, "book").unwrap();
        let refused = PilotEdit::recover(source.clone(), &store, reopened, "tab", |_| {
            Some(square_page())
        });
        assert!(refused.is_err(), "{pointer}");
        document = DocumentDirectory::open(&store, "book").unwrap();
        assert_eq!(fs::read(&path).unwrap(), held, "{pointer}");
        assert!(document.snapshot().drafts.is_some(), "{pointer}");
    }
    drop(document);
    fs::remove_dir_all(root).unwrap();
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
    assert_eq!(only(&read.notes, "tab").text, "legacy");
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

/// Shapes other programs write: without an outline, or with an end past the page.
#[test]
fn changed_shapes_of_other_programs_come_back_after_a_crash() {
    let parsed: Vec<Value> = serde_json::from_str(include_str!("../kinds.parse.json")).unwrap();
    let square = parsed
        .iter()
        .find(|entry| entry["pdfSubtype"] == "Square")
        .unwrap();
    let shape = |number: u32, patch: Value| {
        let mut entry = square.clone();
        entry["objectNumber"] = number.into();
        entry["name"] = format!("shape-{number}").into();
        for (key, value) in patch.as_object().unwrap() {
            entry[key] = value.clone();
        }
        kinds::from_parse(&entry).unwrap()
    };
    let read = [
        shape(101, json!({"color": "transparent", "fillColor": "#ffffff"})),
        shape(102, json!({"strokeWidth": 0.0})),
        shape(
            103,
            json!({"type": "line", "pdfSubtype": "Line", "x": 0.4, "y": 0.4, "x2": 1.02, "y2": -0.03,
                "width": 0.62, "height": 0.43}),
        ),
        shape(
            104,
            json!({"type": "polyline", "pdfSubtype": "Ink", "x": 0.9, "y": 0.4, "width": 0.2,
                "height": 0.1, "points": [{"x": 0.9, "y": 0.4}, {"x": 1.1, "y": 0.5}],
                "strokes": [[{"x": 0.9, "y": 0.4}, {"x": 1.1, "y": 0.5}]]}),
        ),
    ];
    // Each alone, since a record of which nothing is read is refused as a whole.
    for entity in &read {
        let id = entity.identity.id.as_str();
        for change in ["recolour", "move", "delete"] {
            let mut edits = PilotEdit::new("unused.pdf".into(), None);
            edits.import(vec![entity.clone()], "2").unwrap();
            match change {
                "recolour" => {
                    let patch = kinds::style_patch(entity, "opacity", &json!(0.5)).unwrap();
                    edits.update(id, patch).unwrap();
                }
                "move" => {
                    let patch = kinds::moved(entity, -0.01, 0.01).unwrap();
                    edits.update(id, patch).unwrap();
                }
                _ => edits.remove(id).unwrap(),
            }
            let output = encode(&edits, &NoteDrafts::new(), "book", 2)
                .unwrap()
                .unwrap();
            let back = decode(&output, &directory(), &manifest(), "tab", |_| {
                Some(square_page())
            })
            .unwrap_or_else(|error| panic!("{id} {change}: {error}"));
            assert!(!back.unread, "{id} {change}");
            assert_eq!(back.entities.len(), 1, "{id} {change}");
            assert_eq!(back.entities[0].deleted, change == "delete", "{id}");
        }
    }
    // Undo of a saved deletion brings the line back as a new one.
    let mut brought_back = read[2].clone();
    brought_back.identity.pdf_ref = None;
    assert!(validate(&brought_back, square_page()).is_ok());
    // A box stays on the page, up to the rounding the writer takes.
    let mut square = read[0].clone();
    square.fields["rect"]["left"] = json!(0.8);
    for (width, fits) in [(0.2 + 5e-7, true), (0.3, false)] {
        square.fields["rect"]["width"] = json!(width);
        assert_eq!(validate(&square, square_page()).is_ok(), fits, "{width}");
    }
    // Finite, but no number for a PDF.
    let mut far = read[3].clone();
    far.fields["strokes"][0][1]["x"] = json!(1e30);
    assert!(validate(&far, square_page()).is_err());
    let mut wide = read[1].clone();
    wide.fields["strokeWidth"] = json!(1e30);
    assert!(validate(&wide, square_page()).is_err());
    let mut broken = read[2].clone();
    broken
        .fields
        .insert("points".into(), json!([{"x": null, "y": 0.1}]));
    assert!(validate(&broken, square_page()).is_err());
}

#[test]
fn a_draft_with_a_later_stage_type_opens_without_it_and_a_copy_is_kept() {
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
        let (edits, _) = PilotEdit::recover(source.clone(), &store, reopened, "tab", |_| {
            Some(square_page())
        })
        .unwrap();
        assert!(edits.get("new-note").is_some(), "{pointer}");
        drop(edits);
        document = DocumentDirectory::open(&store, "book").unwrap();
        assert_eq!(document.drafts().unwrap().unwrap(), held, "{pointer}");
        // The next edit replaces the draft; the copy stays, and the reader is told of it once.
        let name = document.snapshot().drafts.clone().unwrap();
        let copy = store.root().join("left-out").join(format!("book.{name}"));
        let kept: Value = serde_json::from_slice(&fs::read(&copy).unwrap()).unwrap();
        assert_eq!(kept, held, "{pointer}");
        let untold = left_out::untold(store.root());
        let strings = crate::shell::catalog::Strings::new(0);
        let notices = untold.notices(store.root(), &strings);
        assert_eq!(notices.len(), 1, "{pointer}");
        assert!(notices[0].contains(&*copy.to_string_lossy()), "{pointer}");
        untold.told(store.root()).unwrap();
        assert!(left_out::untold(store.root()).is_empty(), "{pointer}");
    }
    drop(document);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_image_without_its_bytes_or_on_a_missing_page_stays_behind_alone() {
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
        .unwrap()
    };
    let left_behind = |image: Recovered| image.unread && image.entities.len() == 7;
    let whole = |image: Recovered| !image.unread && image.entities.len() == 8;
    assert!(whole(image(raster.clone(), 0)));
    // A saved picture whose saved deletion was undone has only its reference. The engine finds that
    // image in the file and refuses one with another length or digest.
    let stored = json!({"objectNumber": 12, "generationNumber": 0, "byteLength": 8, "sha256": "a".repeat(64)});
    assert!(whole(image(stored.clone(), 0)));
    let mut no_object = stored;
    no_object["objectNumber"] = json!(0);
    assert!(left_behind(image(no_object, 0)));
    let mut without_bytes = raster.clone();
    without_bytes.as_object_mut().unwrap().remove("dataBase64");
    assert!(left_behind(image(without_bytes, 0)));
    let mut bad_digest = raster.clone();
    bad_digest["sha256"] = json!("a".repeat(64));
    assert!(
        left_behind(image(bad_digest, 0)),
        "bytes that are not the named image"
    );
    let mut short = raster.clone();
    short["byteLength"] = json!(raster["byteLength"].as_u64().unwrap() + 1);
    assert!(left_behind(image(short, 0)));
    assert!(
        left_behind(image(raster, 3)),
        "a page the document does not have"
    );
}

/// The predecessor skips a copy beside a reference, and refuses the whole Save when the file has lost
/// the image. A restored picture with its own copy goes into the draft as a new picture instead.
#[test]
fn a_restored_picture_goes_into_the_draft_as_a_picture_of_its_own() {
    let raster = crate::pilot_edit::raster(&tiny_png()).unwrap();
    let restored = Entity {
        kind: Kind::PlacedImage,
        identity: Identity {
            id: "restored".into(),
            pdf_ref: None,
        },
        page_index: 0,
        revision: 3,
        persisted_revision: -1,
        deleted: false,
        author: None,
        materialized: false,
        image_data: raster["dataBase64"].as_str().map(Arc::from),
        fields: Map::from_iter([(
            "image".to_owned(),
            json!({"objectNumber": 12, "generationNumber": 0, "byteLength": 8, "sha256": "a".repeat(64)}),
        )]),
    };
    assert_eq!(portable(restored).fields["image"], raster);
}

/// The real capture with open editors on a saved note and a saved label (no changed fields), and a new
/// sticky note and ink stroke. Electron writes no owner; the native extension gives each editor its tab.
#[test]
fn electron_editors_on_saved_annotations_reopen_with_their_text() {
    let mut record: Value =
        serde_json::from_str(include_str!("electron-m17-editors.json")).unwrap();
    record["annotationRecovery"]["workingCopyRef"] = json!(directory().join("document.pdf"));
    // The predecessor names no tab: the label and note both open in the claiming tab.
    let unowned = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert!(!unowned.unread);
    assert_eq!(unowned.notes.values().count(), 2);
    assert_eq!(
        unowned
            .notes
            .for_tab("tab")
            .find(|n| !n.sticky_note())
            .unwrap()
            .text,
        "box edited"
    );
    assert!(unowned.notes.values().any(|n| n.text == "typing ܫܠܡܐ"));
    assert!(unowned.late.is_empty());
    let drafts = &mut record["annotationRecovery"]["payload"]["drafts"];
    drafts[0]["ownerTabId"] = json!("left");
    drafts[1]["ownerTabId"] = json!("right");
    let read = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert_eq!(read.entities.len(), 2, "the sticky note and the stroke");
    assert_eq!(only(&read.notes, "left").text, "typing ܫܠܡܐ");
    assert!(only(&read.notes, "left").sticky_note());
    assert_eq!(only(&read.notes, "right").text, "box edited");
    assert_eq!(only(&read.notes, "right").base.fields["rect"]["top"], 0.7);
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
    assert_eq!(only(&replay.notes, "left").text, "typing ܫܠܡܐ");
    // Committing the reopened editor changes the saved note in place.
    let mut note = only(&replay.notes, "left").clone();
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
        let draft = only(&recovered.notes, "tab");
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
            assert_eq!(
                only(&recovered.notes, "tab").grows(),
                grows,
                "written: {written}"
            );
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
        let draft = only(&recovered.notes, "tab");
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
    // What a Save leaves of parts it could not write.
    let mut waiting = PilotEdit::new("book.pdf".into(), None);
    Arc::make_mut(&mut waiting.history).recover_metadata(recovered.metadata.clone());
    let left = encode(&waiting, &NoteDrafts::new(), "book", 2)
        .unwrap()
        .unwrap();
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
fn a_metadata_part_out_of_its_schema_leaves_the_others() {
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
        let read = decode(&record, &directory(), &manifest(), "tab", |_| Some(page(0))).unwrap();
        assert!(read.unread, "{pointer}");
        assert_eq!(read.entities.len(), 1, "{pointer}");
        for (part, found) in [
            ("bookmarks", read.metadata.bookmarks.is_some()),
            ("pageLabels", read.metadata.labels.is_some()),
            ("openingPage", read.metadata.opening.is_some()),
        ] {
            assert_eq!(found, !pointer.contains(part), "{pointer}");
        }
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
    let read = decode(&output, &directory(), &manifest(), "claimed", |_| {
        Some(page)
    })
    .unwrap();
    assert!(read.unread);
    assert_eq!(only(&read.notes, "tab").text, "Turned");
    assert_eq!(
        only(&read.notes, "tab").marker(),
        only(&notes, "tab").marker()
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
    let (mut restored, notes) =
        PilotEdit::recover(source.clone(), &store, directory, "left", |_| Some(page)).unwrap();
    restored.import(vec![], &revision).unwrap();
    assert_eq!(only(&notes, "left").text, "Second note");
    assert_eq!(only(&notes, "right").text, "Second label");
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
        .accept_sticky(
            notes
                .for_tab("left")
                .find(|n| n.id() == sticky.id())
                .unwrap()
                .clone(),
        )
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
        assert_eq!(
            read.notes
                .for_tab("left")
                .next()
                .map(|note| note.text.as_str()),
            (key != "text").then_some("Typing"),
            "{key}"
        );
        assert_eq!(only(&read.notes, "right").id(), only(&notes, "right").id());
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
        let read = decode(data, &directory(), &manifest(), "tab", |_| {
            Some(square_page())
        })
        .unwrap();
        assert_eq!(read.entities, [label.clone()]);
        let draft = read
            .notes
            .for_tab("tab")
            .find(|n| n.id() == label.identity.id)
            .unwrap()
            .clone();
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
    assert_eq!(only(&read.notes, "tab").text, "Second");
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
    let note = only(&read.notes, "tab");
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
    assert_eq!(only(&back.notes, "tab").text, saved.fields["text"]);
    assert_eq!(
        only(&back.notes, "tab").label_field("color"),
        Some(&json!("#123456"))
    );
    let read = decode(&data, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    assert!(read.entities.is_empty() && read.changed_fields.is_empty());
    assert_eq!(only(&read.notes, "tab").base.revision, saved.revision);
    let note = only(&read.notes, "tab");
    assert_eq!(
        note.style,
        Map::from_iter([("color".into(), json!("#123456"))])
    );
    assert_eq!(note.base.fields["color"], saved.fields["color"]);
    // Without a readable earlier style the label comes back as the predecessor shows it, and a copy is kept.
    for (key, damaged) in [
        (
            DRAFT_COMMITTED,
            json!({"fields": {"text": "x"}, "changes": []}),
        ),
        (DRAFT_COMMITTED, json!({"fields": {}, "changes": [1]})),
        (DRAFT_COMMITTED, json!("no")),
        (DRAFT_REVISION, json!(shown)),
        (DRAFT_REVISION, json!(-1)),
        (DRAFT_REVISION, json!("0")),
        (DRAFT_REVISION, Value::Null),
    ] {
        let mut data = data.clone();
        data["annotationRecovery"]["payload"]["entities"][0]["identity"][key] = damaged;
        let read = decode(&data, &directory(), &manifest(), "tab", |_| {
            Some(square_page())
        })
        .unwrap();
        assert!(read.unread);
        assert_eq!(read.entities[0].fields["color"], "#123456");
        assert_eq!(only(&read.notes, "tab").text, saved.fields["text"]);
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
    let recovered = only(&read.notes, "tab");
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
    let mut legacy_draft = only(&legacy_read.notes, "tab").clone();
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
    assert_eq!(only(&read.notes, "tab").text, "box still typing");

    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    Arc::make_mut(&mut edits.history).recover(read.entities, read.changed_fields);
    edits.import(read_of_the_same_bytes(), "2").unwrap();
    assert!(edits.dirty());
    let live = edits.get("anno_t1").unwrap();
    assert_eq!(live.fields["color"], "#a1b2c3");
    assert_eq!(live.fields["fontSize"], 22);
    assert_eq!(live.fields["text"], "box");
}

/// The frozen Electron 0.1.637 takes `record` for bytes whose annotations are `seed` and writes it again:
/// what it shows, and its record. `later` is what the reader makes of a text there. `None` where Node is not
/// installed.
fn electron_rewrites(
    seed: &[Entity],
    record: &Value,
    later: Option<(&str, &str)>,
) -> Option<Value> {
    use std::{io::Write, process::Stdio};
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/old-reader");
    let register = scripts
        .join("register.mjs")
        .to_string_lossy()
        .replace('\\', "/");
    let Ok(mut node) = std::process::Command::new("node")
        .arg("--import")
        .arg(format!("file:///{}", register.trim_start_matches('/')))
        .arg(scripts.join("drafts.mjs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    else {
        eprintln!("node is not installed: the way back is checked elsewhere");
        return None;
    };
    let later = later.map(|(from, to)| json!({"from": from, "to": to}));
    let input = json!({"read": seed, "revision": "2", "record": record, "later": later,
        "workingCopy": directory().join("document.pdf")});
    let mut stdin = node.stdin.take().unwrap();
    stdin.write_all(input.to_string().as_bytes()).unwrap();
    drop(stdin);
    let output = node.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    Some(serde_json::from_str(text.trim_end().lines().last().unwrap()).unwrap())
}

/// The reader typed into an open editor whose annotation an Undo in another pane removed, before or after a Save.
#[test]
fn text_typed_over_a_removed_annotation_outlives_the_way_back_to_electron() {
    let mut seed = read_of_the_same_bytes();
    seed.iter_mut()
        .find(|e| e.identity.id == "anno_u1")
        .unwrap()
        .fields
        .insert("subtype".into(), json!("Highlight"));
    for id in ["anno_n1", "anno_t1", "anno_u1"] {
        for removal_saved in [false, true] {
            let case = format!("{id}, removal saved: {removal_saved}");
            let host = seed.iter().find(|e| e.identity.id == id).unwrap();
            let mut note = NoteDraft::editing(host).unwrap();
            note.text = "Typed and never saved".into();
            let mut bytes = seed.clone();
            if removal_saved {
                bytes.retain(|e| e.identity.id != id);
            }
            let mut edits = PilotEdit::new("unused.pdf".into(), None);
            edits.import(bytes.clone(), "2").unwrap();
            if !removal_saved {
                edits.remove(id).unwrap();
            }
            let notes = NoteDrafts::from([("left".into(), note.clone())]);
            let record = encode(&edits, &notes, "book", 2).unwrap().unwrap();
            // The reader closes the old app at once, or changes the text there again.
            for text in [note.text.as_str(), "Changed again in Electron"] {
                let case = format!("{case}, {text}");
                let later = (text != note.text).then_some((note.text.as_str(), text));
                let Some(electron) = electron_rewrites(&bytes, &record, later) else {
                    return;
                };
                assert_eq!(electron["unsaved"], true, "{case}");
                assert_eq!(electron["refused"], json!([]), "{case}");

                // Back in this app the text is in the annotation or in its editor.
                let read = decode(
                    &electron["record"],
                    &directory(),
                    &manifest(),
                    "left",
                    |_| Some(square_page()),
                )
                .unwrap();
                assert!(!read.unread, "{case}");
                let mut edits = PilotEdit::new("unused.pdf".into(), None);
                edits.baseline = crate::pilot_edit::Baseline::Recovering;
                Arc::make_mut(&mut edits.history).recover(read.entities, read.changed_fields);
                edits.import(bytes.clone(), "2").unwrap();
                let in_editor = read.notes.values().any(|open| open.text == text);
                let in_annotation = edits.live().any(|entity| {
                    ["text", "contents"]
                        .iter()
                        .any(|key| entity.fields.get(*key) == Some(&json!(text)))
                });
                assert!(in_editor || in_annotation, "{case}");
                if in_annotation {
                    assert!(edits.dirty(), "{case}");
                }
                assert!(read.notes.values().all(|open| open.text == text), "{case}");
            }
        }
    }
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
                payload["changedFields"][id] = folded["deletion"].clone();
                let key = if id == "anno_t1" { "text" } else { "contents" };
                payload["entities"][0][key] = folded["text"].clone();
                payload["entities"][0]["deleted"] = json!(true);
                payload["drafts"][0]["canonicalRevision"] = json!(baseline.revision);
            }
            let read = decode(&value, &directory(), &manifest(), "left", |_| {
                Some(square_page())
            })
            .unwrap();
            assert_eq!(read.entities.len(), 1, "{id}, legacy={legacy}");
            assert!(read.entities[0].deleted);
            assert_eq!(read.entities[0].identity.id, id);
            let retained = only(&read.notes, "left");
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
        assert_eq!(only(&read.notes, "left").text, draft.text);
        assert!(only(&read.notes, "left").has_local_changes());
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

#[test]
fn same_tab_cards_and_label_recover_even_when_a_sibling_outgrows_the_record() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(Vec::new(), "2").unwrap();
    let page = square_page();
    edits
        .highlight(0, page, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
        .unwrap();
    let mut notes = NoteDrafts::new();
    for (tab, text) in [
        ("a", "One"),
        ("a", "Two"),
        ("a", "Three"),
        ("b", "Four"),
        ("b", "Five"),
    ] {
        let mut note = NoteDraft::sticky(0, page, [30., 150.], "#ffc400").unwrap();
        note.text = text.into();
        notes.insert(tab.into(), note);
    }
    let mut label = NoteDraft::new(0, page, [20., 80., 170., 120.], 12.).unwrap();
    label.text = "Label".into();
    notes.insert("a".into(), label);
    let mut huge = NoteDraft::sticky(0, page, [50., 150.], "#ffc400").unwrap();
    huge.text = "x".repeat(MAX_TEXT + 1);
    notes.insert("a".into(), huge);
    let (kept, error) = recoverable(&notes, || Ok(None)).unwrap();
    assert!(error.is_some());
    let record = encode(&edits, &kept, "book", 2).unwrap().unwrap();
    let read = decode(&record, &directory(), &manifest(), "a", |_| Some(page)).unwrap();
    assert_eq!(read.notes.for_tab("a").count(), 4);
    assert_eq!(read.notes.for_tab("b").count(), 2);
    assert!(read.late.is_empty());
    assert_eq!(read.entities.len(), 1);
}

#[test]
fn sibling_cards_keep_last_stored_text_on_partial_writes() {
    for saving in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("book.pdf");
        fs::write(&source, b"%PDF-1.7\n%%EOF\n").unwrap();
        let store = Store::open(&root.path().join("document-store")).unwrap();
        let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
        edits.import(Vec::new(), "1").unwrap();
        let permit = Arc::new(());
        let revision = crate::engine::file_revision(&source).unwrap();
        let mut notes = NoteDrafts::new();
        for text in ["protected", "old"] {
            let mut n = NoteDraft::sticky(0, page(0), [40., 80.], "#ffd400").unwrap();
            n.text = text.into();
            notes.insert("tab".into(), n);
        }
        edits
            .clone()
            .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
            .unwrap();
        let id = edits.directory_id().unwrap();
        let during = crate::pilot_edit::DuringSave::new(edits.clone());
        if saving {
            let mut slot = edits.document.directory.lock().unwrap();
            let doc = slot.as_mut().unwrap();
            let (files, _) = doc.begin_meanwhile();
            during.begin(files, doc.id(), 1);
        }
        notes.0[0].1.text = "x".repeat(MAX_TEXT + 1);
        for text in ["new", "newest"] {
            notes.0[1].1.text = text.into();
            if saving {
                let _ = during.update(edits.clone(), notes.clone());
                assert_eq!(during.write(), Some(false));
            } else {
                edits
                    .clone()
                    .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
                    .unwrap_err();
            }
        }
        drop(during);
        drop(edits);
        let doc = DocumentDirectory::open(&store, &id).unwrap();
        let (_, restored) =
            PilotEdit::recover(source, &store, doc, "tab", |_| Some(page(0))).unwrap();
        for ((_, n), expected) in notes.iter().zip(["protected", "newest"]) {
            assert_eq!(
                restored
                    .for_tab("tab")
                    .find(|r| r.id() == n.id())
                    .map(|r| r.text.as_str()),
                Some(expected),
                "saving={saving}"
            );
        }
    }
}

/// v0.2.0 and the v0.2.1 nightlies seat one editor per owner and import the rest as late edits.
/// Exercise their admission rule with the v3 codec and the shared late-edit implementation.
#[test]
fn sibling_cards_round_trip_through_one_editor_per_tab() {
    let mut seed = read_of_the_same_bytes();
    seed.iter_mut()
        .find(|e| e.identity.id == "anno_u1")
        .unwrap()
        .fields
        .insert("subtype".into(), json!("Highlight"));
    for deleted in [false, true] {
        let mut edits = PilotEdit::new("unused.pdf".into(), None);
        edits.import(seed.clone(), "2").unwrap();
        let mut notes = NoteDrafts::new();
        let mut fresh = NoteDraft::sticky(0, square_page(), [35., 150.], "#ffc400").unwrap();
        fresh.text = "new card".into();
        notes.insert("tab".into(), fresh);
        for (id, text) in [("anno_n1", "existing card"), ("anno_u1", "markup comment")] {
            let mut draft = NoteDraft::editing(edits.get(id).unwrap()).unwrap();
            draft.text = text.into();
            notes.insert("tab".into(), draft);
        }
        if deleted {
            edits.remove("anno_n1").unwrap();
        }
        let read = |record: &Value| {
            decode(record, &directory(), &manifest(), "tab", |_| {
                Some(square_page())
            })
            .unwrap()
        };
        let record = encode(&edits, &notes, "book", 2).unwrap().unwrap();
        let recovered = read(&record);
        assert!(!recovered.unread);
        assert_eq!(
            recovered
                .notes
                .for_tab("tab")
                .map(|n| n.text.as_str())
                .collect::<Vec<_>>(),
            ["new card", "existing card", "markup comment"],
            "the last card receives typing after restore, deleted={deleted}"
        );
        let mut old = PilotEdit::new("unused.pdf".into(), None);
        old.baseline = crate::pilot_edit::Baseline::Recovering;
        Arc::make_mut(&mut old.history).recover(recovered.entities, recovered.changed_fields);
        let mut open = NoteDrafts::new();
        for (owner, n) in recovered.notes.0 {
            if open.for_tab(&owner).next().is_none() {
                open.insert(owner, n)
            } else {
                old.late.extend(LateEdit::of_note(n))
            }
        }
        old.import(seed.clone(), "2").unwrap();
        let again = read(&encode(&old, &open, "book", 2).unwrap().unwrap());
        assert_eq!(again.notes.values().count(), 1);
        for text in ["new card", "existing card", "markup comment"] {
            assert!(
                again.notes.values().any(|n| n.text == text)
                    || again
                        .entities
                        .iter()
                        .any(|e| !e.deleted && e.fields.get("contents").is_some_and(|v| v == text)),
                "{text}, deleted={deleted}"
            );
        }
    }
}

#[test]
fn editor_only_recovery_never_overwrites_another_sticky_note() {
    let original = read_of_the_same_bytes().remove(0);
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(vec![original.clone()], "2").unwrap();
    let mut draft = NoteDraft::editing(&original).unwrap();
    draft.text = "typed".into();
    let notes = NoteDrafts::from([("tab".into(), draft)]);
    let record = encode(&edits, &notes, "book", 2).unwrap().unwrap();
    for matched in [true, false] {
        let mut file = original.clone();
        if !matched {
            file.identity.pdf_ref = Some("7 0 R".into());
        }
        let mut read = decode(&record, &directory(), &manifest(), "tab", |_| {
            Some(square_page())
        })
        .unwrap();
        let mut restored = PilotEdit::new("unused.pdf".into(), None);
        restored.baseline = crate::pilot_edit::Baseline::Recovering;
        Arc::make_mut(&mut restored.history).recover(read.entities, read.changed_fields);
        restored
            .import_with_pages(vec![file], "2", &[square_page()])
            .unwrap();
        restored.reconcile_recovered_notes(&mut read.notes, &[square_page()]);
        restored
            .accept_sticky(only(&read.notes, "tab").clone())
            .unwrap();
        assert_eq!(restored.live().count(), if matched { 1 } else { 2 });
        let typed = restored
            .live()
            .find(|e| e.fields["contents"] == "typed")
            .unwrap();
        assert_eq!(
            typed.identity.pdf_ref.as_deref(),
            matched.then_some("5 0 R")
        );
        if !matched {
            assert!(
                restored
                    .live()
                    .any(|e| e.identity.pdf_ref.as_deref() == Some("7 0 R")
                        && e.fields["contents"] == "hello note")
            );
        }
    }
}

// Exercise the older one-editor reader's late replay even though both cards now fit.
fn defer_card(notes: &mut NoteDrafts, late: &mut Vec<LateEdit>, id: &str) {
    assert_eq!(notes.for_tab("tab").count(), 2);
    let index = notes.0.iter().position(|(_, n)| n.id() == id).unwrap();
    let (_, second) = notes.0.remove(index);
    late.extend(LateEdit::of_note(second));
}

#[test]
fn a_second_recovered_editor_copies_its_words_instead_of_changing_a_namesake() {
    let mut record: Value =
        serde_json::from_str(include_str!("electron-m17-editors.json")).unwrap();
    record["annotationRecovery"]["workingCopyRef"] = json!(directory().join("document.pdf"));
    let mut read = decode(&record, &directory(), &manifest(), "tab", |_| {
        Some(square_page())
    })
    .unwrap();
    defer_card(&mut read.notes, &mut read.late, "anno_n1");
    assert_eq!(only(&read.notes, "tab").text, "box edited");
    assert_eq!(read.late.len(), 1);
    let mut bytes = read_of_the_same_bytes();
    let other = bytes
        .iter_mut()
        .find(|e| e.identity.id == "anno_n1")
        .unwrap();
    other.page_index = 1;
    other.identity.pdf_ref = Some("40 0 R".into());
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.baseline = crate::pilot_edit::Baseline::Recovering;
    Arc::make_mut(&mut edits.history).recover(read.entities, read.changed_fields);
    edits.late = read.late;
    edits
        .import_with_pages(bytes, "2", &[square_page(); 2])
        .unwrap();
    let survivor = edits.get("anno_n1").unwrap();
    assert_eq!(survivor.fields["contents"], "hello note");
    let copies: Vec<_> = edits
        .live()
        .filter(|e| e.fields.get("contents").and_then(Value::as_str) == Some("typing ܫܠܡܐ"))
        .collect();
    assert_eq!(copies.len(), 1);
    assert!(copies[0].identity.pdf_ref.is_none());
    assert_eq!(copies[0].page_index, 0);
}

#[test]
fn a_second_recovered_editor_updates_its_unsaved_or_displaced_note_once() {
    for displaced in [false, true] {
        let mut edits = PilotEdit::new("unused.pdf".into(), None);
        let mut bytes = Vec::new();
        if displaced {
            bytes.push(read_of_the_same_bytes().remove(0));
        }
        edits.import(bytes.clone(), "2").unwrap();
        let new_note = || NoteDraft::sticky(0, square_page(), [38., 150.], "#ffc400").unwrap();
        let mut pending = if displaced {
            NoteDraft::editing(&bytes[0]).unwrap()
        } else {
            new_note()
        };
        pending.text = "committed".into();
        let id = pending.id().to_owned();
        edits.accept_sticky(pending).unwrap();
        let mut reopened = NoteDraft::editing(edits.get(&id).unwrap()).unwrap();
        reopened.text = "typed".into();
        let mut first = new_note();
        first.text = "first".into();
        let notes = NoteDrafts::from([("gone".into(), first), ("lost".into(), reopened)]);
        let record = encode(&edits, &notes, "book", 2).unwrap().unwrap();
        let mut read = decode(&record, &directory(), &manifest(), "tab", |_| {
            Some(square_page())
        })
        .unwrap();
        assert_eq!(read.notes.values().count(), 2);
        let mut restored = PilotEdit::new("unused.pdf".into(), None);
        restored.baseline = crate::pilot_edit::Baseline::Recovering;
        Arc::make_mut(&mut restored.history).recover(read.entities, read.changed_fields);
        restored.seat_notes(&mut read.notes, "tab", &[]);
        assert_eq!(
            read.notes
                .for_tab("tab")
                .map(|n| n.text.as_str())
                .collect::<Vec<_>>(),
            ["first", "typed"]
        );
        defer_card(&mut read.notes, &mut restored.late, &id);
        assert_eq!(only(&read.notes, "tab").text, "first");
        assert_eq!(restored.late.len(), 1);
        if displaced {
            bytes[0].page_index = 1;
            bytes[0].identity.pdf_ref = Some("40 0 R".into());
        }
        restored
            .import_with_pages(bytes, "2", &[square_page(); 2])
            .unwrap();
        let pending = restored.get(&id).unwrap();
        assert_eq!(pending.fields["contents"], "typed");
        assert!(pending.identity.pdf_ref.is_none());
        assert_eq!(restored.live().count(), 1 + usize::from(displaced));
        if displaced {
            assert!(
                restored
                    .live()
                    .any(|e| e.identity.pdf_ref.as_deref() == Some("40 0 R")
                        && e.fields["contents"] == "hello note")
            );
        }
    }
}
