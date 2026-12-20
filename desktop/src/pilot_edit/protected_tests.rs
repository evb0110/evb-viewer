//! The open's own working copy without the engine (M18): what its last view keeps, and the password.
use super::{PilotEdit, Secret};
use crate::store::{
    Store,
    directory::{Change, DocumentDirectory, Init, Mutation, Name, Source},
    manifest::DOCUMENTS_DIR,
};
use std::fs;

/// A document whose working revision is a rewrite of `source`, the open's own when `marked`.
fn document(store: &Store, source: &std::path::Path, open_only: bool, marked: bool) -> PilotEdit {
    let mut doc = DocumentDirectory::create(
        store,
        Name::File("book.pdf"),
        None,
        Init::Destination(source),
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
    if marked {
        doc.mark_prepared_open().unwrap();
    }
    let edits = PilotEdit::new(source.to_owned(), Some(store.clone()));
    *edits.document.directory.lock().unwrap() = Some(doc);
    edits
}

#[test]
fn the_last_view_removes_only_an_unedited_prepared_copy() {
    let root = crate::store::testing::scratch("prepared-retire");
    let store = Store::open(&root).unwrap();
    let source = root.join("book.pdf");
    fs::write(&source, b"%PDF-1.7 source").unwrap();
    let prepared = document(&store, &source, true, true);
    let generated = document(&store, &source, false, false);
    let plain_open = document(&store, &source, true, false);
    let ids = [&prepared, &generated, &plain_open].map(|edits| edits.directory_id().unwrap());
    for edits in [&prepared, &generated, &plain_open] {
        edits.retire(false).unwrap();
    }
    let exists = |id: &str| root.join(DOCUMENTS_DIR).join(id).exists();
    assert!(!exists(&ids[0]), "the decrypted or repaired copy goes");
    assert!(exists(&ids[1]), "unsaved generated output stays");
    assert!(exists(&ids[2]), "an unmarked rewrite stays as before");
    assert_eq!(fs::read(&source).unwrap(), b"%PDF-1.7 source");
    fs::remove_dir_all(root).unwrap();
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
