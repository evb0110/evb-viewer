//! The open's own working copy without the engine (M18): what its last view keeps, and the password.
use super::{PilotEdit, Secret};
use crate::store::{
    Store, StoreError,
    directory::{Change, DocumentDirectory, Init, Mutation, Name, SaveOptions, SaveResult, Source},
    drill::testing as hooks,
    manifest::{DOCUMENTS_DIR, MANIFEST_NAME, PreparedOpen},
};
use std::fs;

/// A document whose working revision is a rewrite of `source`.
fn document(
    store: &Store,
    source: &std::path::Path,
    open_only: bool,
    prepared: Option<PreparedOpen>,
) -> PilotEdit {
    let mut doc = DocumentDirectory::create(
        store,
        Name::File("book.pdf"),
        None,
        prepared.map_or(Init::Destination(source), |kind| {
            Init::Prepared(source, kind)
        }),
    )
    .unwrap();
    doc.mutate(
        None,
        Mutation::new(Change::Rewrite {
            source: Source::Bytes(b"%PDF-1.7 working copy"),
            imported: false,
            open_only,
            destination: None,
        }),
    )
    .unwrap();
    let edits = PilotEdit::new(source.to_owned(), Some(store.clone()));
    *edits.document.directory.lock().unwrap() = Some(doc);
    edits
}

/// An edited document opened with its password, or the same one recovered after a crash.
pub(crate) fn decrypted(store: &Store, source: &std::path::Path, recovered: bool) -> PilotEdit {
    let edits = document(store, source, true, Some(PreparedOpen::Decrypted));
    {
        let mut slot = edits.document.directory.lock().unwrap();
        let doc = slot.as_mut().unwrap();
        let expected = doc.state().current.map(|revision| revision.id);
        doc.mutate(expected, Mutation::new(Change::Append(b" and edit")))
            .unwrap();
    }
    if !recovered {
        return edits;
    }
    let id = edits.directory_id().unwrap();
    drop(edits);
    recover(store, source, &id)
}

fn recover(store: &Store, source: &std::path::Path, id: &str) -> PilotEdit {
    let doc = DocumentDirectory::open(store, id).unwrap();
    PilotEdit::recover(source.to_owned(), store, doc, "tab", |_| None)
        .unwrap()
        .0
}

/// The working rewrite has lost the signature page. The engine is absent in this test.
#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn a_recovered_rewrite_checks_the_original_and_allows_an_empty_field() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    for filled in [false, true] {
        let source = root.path().join(format!("form-{filled}.pdf"));
        super::protected_process_tests::signature_field(&source, filled);
        let original = fs::read(&source).unwrap();
        let edits = document(&store, &source, false, None);
        let id = edits.directory_id().unwrap();
        drop(edits);
        let mut edits = recover(&store, &source, &id);
        let saved = edits.save(None, "", &[]);
        if filled {
            assert_eq!(saved.unwrap_err().code, "save-as");
            assert_eq!(fs::read(&source).unwrap(), original);
            assert!(edits.dirty());
        } else {
            saved.unwrap();
            assert_eq!(fs::read(&source).unwrap(), b"%PDF-1.7 working copy");
        }
    }
}

#[test]
fn recovery_knows_the_original_that_was_moved_while_the_app_was_away() {
    use crate::store::witness::{approval, same_version};

    let root = crate::store::testing::scratch("prepared-moved");
    let store = Store::open(&root.join("store")).unwrap();
    let (source, moved) = (root.join("book.pdf"), root.join("moved.pdf"));
    fs::write(&source, b"%PDF-1.7 source").unwrap();
    let edits = decrypted(&store, &source, false);
    let id = edits.directory_id().unwrap();
    drop(edits);
    fs::rename(&source, &moved).unwrap();
    let recovered = recover(&store, &source, &id);
    assert!(recovered.opened_decrypted());
    assert!(same_version(
        recovered.projection().version.as_deref(),
        approval(&moved).unwrap().as_deref()
    ));
    drop(recovered);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_last_view_removes_only_an_unedited_prepared_copy() {
    let root = crate::store::testing::scratch("prepared-retire");
    let store = Store::open(&root).unwrap();
    let source = root.join("book.pdf");
    fs::write(&source, b"%PDF-1.7 source").unwrap();
    let prepared = document(&store, &source, true, Some(PreparedOpen::Repaired));
    let generated = document(&store, &source, false, None);
    let plain_open = document(&store, &source, true, None);
    let ids = [&prepared, &generated, &plain_open].map(|edits| edits.directory_id().unwrap());
    for edits in [&prepared, &generated, &plain_open] {
        assert!(!edits.opened_decrypted());
        edits.retire(false).unwrap();
    }
    let exists = |id: &str| root.join(DOCUMENTS_DIR).join(id).exists();
    assert!(!exists(&ids[0]), "the decrypted or repaired copy goes");
    assert!(exists(&ids[1]), "unsaved generated output stays");
    assert!(exists(&ids[2]), "an unmarked rewrite stays as before");
    assert_eq!(fs::read(&source).unwrap(), b"%PDF-1.7 source");
    fs::remove_dir_all(root).unwrap();
}

/// The damaged original may hold pages its repaired copy lacks: no Save replaces it, after a crash
/// neither, until a Save As to another file.
#[test]
fn recovery_keeps_an_incomplete_original_from_every_save() {
    let root = crate::store::testing::scratch("prepared-incomplete");
    let store = Store::open(&root.join("store")).unwrap();
    let source = root.join("book.pdf");
    let copy = root.join("copy.pdf");
    fs::write(&source, b"%PDF-1.7 cut off").unwrap();
    let whole = document(&store, &source, true, Some(PreparedOpen::Repaired));
    assert!(!whole.needs_save_as() && !whole.projection().pages_missing);
    whole.retire(false).unwrap();
    let edits = document(&store, &source, true, Some(PreparedOpen::Incomplete));
    let id = edits.directory_id().unwrap();
    {
        let mut slot = edits.document.directory.lock().unwrap();
        let doc = slot.as_mut().unwrap();
        doc.protect_incomplete_original(&source).unwrap();
        let expected = doc.state().current.map(|revision| revision.id);
        doc.mutate(expected, Mutation::new(Change::Append(b" and edit")))
            .unwrap();
    }
    assert!(edits.needs_save_as() && edits.projection().pages_missing);
    // The crash: nothing retires the document.
    drop(edits);
    let recover = || {
        let doc = DocumentDirectory::open(&store, &id).unwrap();
        let path = doc.state().destination.unwrap().into();
        PilotEdit::recover(path, &store, doc, "tab", |_| None)
            .unwrap()
            .0
    };
    let recovered = recover();
    assert!(recovered.dirty());
    assert!(recovered.needs_save_as() && recovered.projection().pages_missing);
    {
        let mut slot = recovered.document.directory.lock().unwrap();
        let doc = slot.as_mut().unwrap();
        let expected = doc.state().current.map(|revision| revision.id);
        let mut save = |save_as| {
            doc.save(SaveOptions {
                expected,
                save_as,
                ..SaveOptions::default()
            })
        };
        assert!(matches!(save(None), Ok(SaveResult::NeedsSaveAs)));
        assert!(matches!(
            save(Some(source.as_path())),
            Err(StoreError::IncompleteOriginal)
        ));
        assert_eq!(fs::read(&source).unwrap(), b"%PDF-1.7 cut off");
        assert!(matches!(
            save(Some(copy.as_path())),
            Ok(SaveResult::Saved { .. })
        ));
    }
    assert!(!recovered.needs_save_as() && !recovered.projection().pages_missing);
    drop(recovered);
    let published = recover();
    assert!(!published.needs_save_as() && !published.projection().pages_missing);
    assert_eq!(fs::read(&source).unwrap(), b"%PDF-1.7 cut off");
    assert_eq!(fs::read(&copy).unwrap(), b"%PDF-1.7 working copy and edit");
    published.retire(false).unwrap();
    fs::remove_dir_all(root).unwrap();
}

/// A version before the check left no word on missing pages in a repaired draft: that is no proof that
/// it has them all. A draft that says so, a decrypted one and an ordinary one save as before.
#[test]
fn a_recovered_repair_without_a_completeness_record_needs_save_as() {
    let root = crate::store::testing::scratch("prepared-unrecorded");
    let store = Store::open(&root.join("store")).unwrap();
    let source = root.join("book.pdf");
    let copy = root.join("copy.pdf");
    let damaged = b"%PDF-1.7 damaged";
    // A draft with an edit, as a crash leaves it.
    let crashed = |prepared, recorded: bool| {
        fs::write(&source, damaged).unwrap();
        let edits = document(&store, &source, true, prepared);
        let id = edits.directory_id().unwrap();
        {
            let mut slot = edits.document.directory.lock().unwrap();
            let doc = slot.as_mut().unwrap();
            let expected = doc.state().current.map(|revision| revision.id);
            doc.mutate(expected, Mutation::new(Change::Append(b" and edit")))
                .unwrap();
        }
        drop(edits);
        if !recorded {
            let path = root.join("store").join(DOCUMENTS_DIR).join(&id);
            let path = path.join(MANIFEST_NAME);
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            manifest.as_object_mut().unwrap().remove("evbPagesComplete");
            fs::write(&path, manifest.to_string()).unwrap();
        }
        id
    };
    let recover = |id: &str| {
        let doc = DocumentDirectory::open(&store, id).unwrap();
        let path = doc.state().destination.unwrap().into();
        PilotEdit::recover(path, &store, doc, "tab", |_| None)
            .unwrap()
            .0
    };
    let save = |edits: &PilotEdit, save_as| {
        let mut slot = edits.document.directory.lock().unwrap();
        let doc = slot.as_mut().unwrap();
        let expected = doc.state().current.map(|revision| revision.id);
        doc.save(SaveOptions {
            expected,
            save_as,
            ..SaveOptions::default()
        })
    };

    let id = crashed(Some(PreparedOpen::Repaired), false);
    let record = |id: &str| crate::store::signed::read(store.root(), id);
    assert_eq!(record(&id), None);
    // Again after a second start.
    for _ in 0..2 {
        let opened = DocumentDirectory::open(&store, &id).unwrap();
        let original = opened.state().destination.unwrap();
        drop(opened);
        assert_eq!(
            record(&id),
            Some(crate::store::signed::capture(original.as_ref())),
            "on disk before the draft is shown, for the old app after a crash"
        );
        let old = recover(&id);
        assert!(old.dirty() && old.needs_save_as() && old.projection().pages_missing);
        assert!(matches!(save(&old, None), Ok(SaveResult::NeedsSaveAs)));
        assert!(matches!(
            save(&old, Some(&source)),
            Err(StoreError::IncompleteOriginal)
        ));
        assert_eq!(fs::read(&source).unwrap(), damaged);
    }
    let old = recover(&id);
    assert!(matches!(
        save(&old, Some(&copy)),
        Ok(SaveResult::Saved { .. })
    ));
    assert!(!old.needs_save_as() && !old.projection().pages_missing);
    drop(old);
    let old = recover(&id);
    assert!(!old.needs_save_as() && !old.projection().pages_missing);
    assert_eq!(record(&id), None);
    // The copy is the document's own file now: a plain Save writes to it.
    {
        let mut slot = old.document.directory.lock().unwrap();
        let doc = slot.as_mut().unwrap();
        let expected = doc.state().current.map(|revision| revision.id);
        doc.mutate(expected, Mutation::new(Change::Append(b" and more")))
            .unwrap();
    }
    assert!(matches!(save(&old, None), Ok(SaveResult::Saved { .. })));
    assert!(fs::read(&copy).unwrap().ends_with(b" and edit and more"));
    old.retire(false).unwrap();
    assert_eq!(fs::read(&source).unwrap(), damaged);

    // The original has another name since, and its old name is free or another file's.
    let renamed = root.join("renamed.pdf");
    for replaced in [false, true] {
        let id = crashed(Some(PreparedOpen::Repaired), false);
        fs::rename(&source, &renamed).unwrap();
        if replaced {
            fs::write(&source, b"%PDF-1.7 another").unwrap();
        }
        for _ in 0..2 {
            let old = recover(&id);
            assert!(old.needs_save_as());
            for original in [&renamed, &source] {
                assert!(matches!(
                    save(&old, Some(original)),
                    Err(StoreError::IncompleteOriginal)
                ));
            }
            assert_eq!(fs::read(&renamed).unwrap(), damaged);
        }
        recover(&id).retire(true).unwrap();
    }

    // The record cannot be written: the draft is protected all the same.
    let id = crashed(Some(PreparedOpen::Repaired), false);
    let records = store.root().join(crate::store::signed::DIR);
    let _ = fs::remove_dir_all(&records);
    fs::write(&records, b"").unwrap();
    let old = recover(&id);
    assert_eq!(record(&id), None);
    assert!(old.needs_save_as());
    assert!(matches!(save(&old, None), Ok(SaveResult::NeedsSaveAs)));
    assert!(matches!(
        save(&old, Some(&source)),
        Err(StoreError::IncompleteOriginal)
    ));
    drop(old);
    fs::remove_file(&records).unwrap();
    recover(&id).retire(true).unwrap();
    assert_eq!(fs::read(&source).unwrap(), damaged);

    for (prepared, recorded) in [
        (Some(PreparedOpen::Repaired), true),
        (Some(PreparedOpen::Decrypted), false),
        (None, false),
    ] {
        let edits = recover(&crashed(prepared, recorded));
        assert!(!edits.needs_save_as() && !edits.projection().pages_missing);
        assert!(matches!(save(&edits, None), Ok(SaveResult::Saved { .. })));
        assert_eq!(
            fs::read(&source).unwrap(),
            b"%PDF-1.7 working copy and edit"
        );
        // The file is this app's own now, whatever came before.
        assert!(!edits.needs_save_as() && !edits.projection().pages_missing);
        edits.retire(false).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

/// A Save whose own repair may lose pages writes nothing and protects the file from then on.
#[test]
fn a_repair_that_may_lose_pages_protects_a_document_that_opened_whole() {
    let root = crate::store::testing::scratch("save-incomplete");
    let store = Store::open(&root.join("store")).unwrap();
    let source = root.join("book.pdf");
    fs::write(&source, b"%PDF-1.7 source").unwrap();
    let edits = document(&store, &source, false, None);
    {
        let mut slot = edits.document.directory.lock().unwrap();
        let doc = slot.as_mut().unwrap();
        super::keep_incomplete_original(doc, Some(&source)).unwrap();
        let expected = doc.state().current.map(|current| current.id);
        assert!(matches!(
            doc.save(SaveOptions {
                expected,
                save_as: Some(&source),
                ..SaveOptions::default()
            }),
            Err(StoreError::IncompleteOriginal)
        ));
        let refused = super::keep_incomplete_original(doc, None);
        assert_eq!(refused.unwrap_err().code, "save-as");
    }
    assert!(edits.needs_save_as() && edits.projection().pages_missing);
    assert_eq!(fs::read(&source).unwrap(), b"%PDF-1.7 source");
    edits.retire(true).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn recovery_keeps_the_decryption_warning_until_publication_is_confirmed() {
    for interrupted in [false, true] {
        let root = crate::store::testing::scratch("prepared-recover");
        let store = Store::open(&root.join("store")).unwrap();
        let source = root.join("book.pdf");
        let copy = root.join("copy.pdf");
        fs::write(&source, b"%PDF-1.7 source").unwrap();
        let edits = document(&store, &source, true, Some(PreparedOpen::Decrypted));
        assert!(edits.opened_decrypted());
        let id = edits.directory_id().unwrap();
        drop(edits);
        let mut doc = DocumentDirectory::open(&store, &id).unwrap();
        let expected = doc.state().current.map(|revision| revision.id);
        doc.mutate(expected, Mutation::new(Change::Append(b" and edit")))
            .unwrap();
        let expected = doc.state().current.map(|revision| revision.id);
        fs::write(&source, b"%PDF-1.7 other writer").unwrap();
        assert!(matches!(
            doc.save(SaveOptions {
                expected,
                ..SaveOptions::default()
            }),
            Ok(SaveResult::Conflict { .. })
        ));
        drop(doc);
        let recover = || {
            let doc = DocumentDirectory::open(&store, &id).unwrap();
            let path = doc.state().destination.unwrap().into();
            PilotEdit::recover(path, &store, doc, "tab", |_| None)
                .unwrap()
                .0
        };
        let recovered = recover();
        assert!(recovered.opened_decrypted());
        assert!(recovered.dirty());
        drop(recovered);
        let mut doc = DocumentDirectory::open(&store, &id).unwrap();
        if interrupted {
            hooks::on("s5-before-acknowledge", || {
                Err(std::io::Error::other("stop"))
            });
        }
        let saved = doc.save(SaveOptions {
            expected,
            save_as: Some(&copy),
            ..SaveOptions::default()
        });
        hooks::clear();
        if interrupted {
            assert!(saved.is_err());
            assert!(doc.snapshot().pending_publish.is_some());
        } else {
            assert!(matches!(saved, Ok(SaveResult::Saved { .. })));
            assert!(!doc.snapshot().opened_decrypted());
        }
        drop(doc);
        let published = recover();
        assert!(!published.opened_decrypted());
        assert!(!published.dirty());
        assert_eq!(fs::read(&source).unwrap(), b"%PDF-1.7 other writer");
        assert_eq!(fs::read(&copy).unwrap(), b"%PDF-1.7 working copy and edit");
        published.retire(false).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_secret_holds_at_most_the_engine_ceiling_and_moves_out_whole() {
    let mut secret = Secret::default();
    secret.push("pa");
    secret.push("ß");
    assert_eq!(secret.chars(), 3);
    secret.pop();
    assert_eq!(secret.chars(), 2);
    secret.push(&"x".repeat(super::protected::MAX_PASSWORD_BYTES));
    assert_eq!(
        secret.chars(),
        2,
        "a paste past the ceiling is refused whole"
    );
    let taken = secret.take();
    assert!(secret.is_empty());
    assert_eq!(taken.chars(), 2);
}

#[test]
fn unsigned_proof_follows_exact_revisions_and_clears_when_unproven() {
    use std::sync::atomic::Ordering;

    let edits = PilotEdit::new("book.pdf".into(), None);
    let slot = &edits.document;
    assert_eq!(slot.unsigned.load(Ordering::Relaxed), 0);

    edits.note_opened_signature(Some(false));
    assert_eq!(slot.unsigned.load(Ordering::Relaxed), 1);

    // An unproven output (signed or unknown) clears the proof.
    slot.advance_unsigned(1, 2, Some(false));
    assert_eq!(slot.unsigned.load(Ordering::Relaxed), 2);
    slot.advance_unsigned(2, 3, Some(true));
    assert_eq!(slot.unsigned.load(Ordering::Relaxed), 0);

    // Once cleared, a later unsigned output does not restore the proof without checking the original.
    slot.advance_unsigned(3, 4, Some(false));
    assert_eq!(slot.unsigned.load(Ordering::Relaxed), 0);

    // An unknown output also clears an existing proof.
    edits.note_opened_signature(Some(false));
    slot.advance_unsigned(1, 2, None);
    assert_eq!(slot.unsigned.load(Ordering::Relaxed), 0);

    // Opening a signed or unknown file never sets an unsigned proof.
    edits.note_opened_signature(Some(true));
    assert_eq!(slot.unsigned.load(Ordering::Relaxed), 0);
    slot.advance_unsigned(1, 2, Some(false));
    assert_eq!(slot.unsigned.load(Ordering::Relaxed), 0);

    // Restoring another revision clears the proof.
    edits.note_opened_signature(Some(false));
    slot.clear_unsigned();
    assert_eq!(slot.unsigned.load(Ordering::Relaxed), 0);
}
