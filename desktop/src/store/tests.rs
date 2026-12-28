//! Store checks on disposable copies (M12): the Save transaction, Appendix A rows A20 and A21, and the
//! interruption table of section 10.2 with real process kills. Each drill starts this test binary again as
//! a child that runs one Save up to a named point and waits there; the parent kills it, then opens the copy
//! as the next start would and checks the destination bytes, the kept files and the document's state.

use super::directory::{
    Change, DocumentDirectory, DraftGuard, DraftResult, DraftsAfter, Init, Mutation,
    MutationResult, Name, RestoreResult, SaveOptions, SaveResult, Source,
};
use super::drill::{self, testing as hooks};
use super::kept_notices::{self, KeptCause, KeptOriginal};
use super::publication::{self, Expected};
use super::{Store, StoreError, fsio, manifest, replace, signed, testing, witness};
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod foreign;

const ORIGINAL: &[u8] = b"%PDF-1.7\n% original bytes of the person's file\n%%EOF\n";
const EDIT_A: &[u8] = b"\n% edit A appended by the native app\n%%EOF\n";
const EDIT_B: &[u8] = b"\n% edit B, made while A was publishing\n%%EOF\n";
const EXTERNAL: &[u8] =
    b"%PDF-1.7\n% another program rewrote this file, and it is longer now\n%%EOF\n";

struct Fixture {
    base: PathBuf,
    files: PathBuf,
    store: Store,
    /// A scratch copy this test made, removed when it ends; a drill child's or an exported copy stays.
    owned: bool,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.owned && !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.base);
        }
    }
}

impl Fixture {
    fn new(label: &str) -> Self {
        let mut fixture = Self::at(testing::scratch(label));
        fixture.owned = true;
        fixture
    }

    fn at(base: PathBuf) -> Self {
        let files = base.join("files");
        fs::create_dir_all(&files).unwrap();
        let store = Store::open(&base.join("profile-copy").join("document-store")).unwrap();
        Self {
            base,
            files,
            store,
            owned: false,
        }
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.files.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn open_from(&self, path: &Path) -> DocumentDirectory {
        DocumentDirectory::create(
            &self.store,
            Name::File(&path.file_name().unwrap().to_string_lossy()),
            Some("doc".into()),
            Init::Destination(path),
        )
        .unwrap()
    }

    fn reopen(&self) -> DocumentDirectory {
        DocumentDirectory::open(&self.store, "doc").unwrap()
    }

    /// Every entry beside the person's files, sorted.
    fn beside(&self) -> Vec<String> {
        let mut names = super::fsio::list(&self.files).unwrap();
        names.sort();
        names
    }

    fn doc_dir(&self) -> PathBuf {
        self.store.root().join("documents").join("doc")
    }
}

/// The spelling the store keeps a destination under: its folder resolved.
fn resolved(path: &Path) -> String {
    super::fsio::resolve_destination(path)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// A symbolic link at `link` to `target`; false where this system or account cannot make one.
fn make_link(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link).is_ok();
    #[cfg(windows)]
    return if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    } else {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    };
    #[cfg(not(any(unix, windows)))]
    return false;
}

fn concat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

fn append(doc: &mut DocumentDirectory, bytes: &[u8]) -> manifest::Revision {
    let expected = doc.state().current.map(|current| current.id);
    match doc
        .mutate(expected, Mutation::new(Change::Append(bytes)))
        .unwrap()
    {
        MutationResult::Committed(revision) => revision,
        other => panic!("the edit did not commit: {other:?}"),
    }
}

fn save(doc: &mut DocumentDirectory) -> SaveResult {
    try_save(doc).unwrap()
}

fn try_save(doc: &mut DocumentDirectory) -> Result<SaveResult, StoreError> {
    let state = doc.state();
    doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        ..SaveOptions::default()
    })
}

fn save_as(doc: &mut DocumentDirectory, target: &Path) -> Result<SaveResult, StoreError> {
    let state = doc.state();
    doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        save_as: Some(target),
        ..SaveOptions::default()
    })
}

fn current_bytes(doc: &DocumentDirectory) -> Vec<u8> {
    let current = doc.state().current.expect("bytes of its own");
    doc.read(0, current.length).unwrap()
}

fn assert_saved(result: &SaveResult) {
    assert!(
        matches!(
            result,
            SaveResult::Saved {
                kept_original: None,
                acknowledgment_error: None,
                ..
            }
        ),
        "{result:?}"
    );
}

#[cfg(unix)]
#[test]
fn publication_flush_failure_keeps_edits_and_original_until_confirmed() {
    for code in [libc::EIO, libc::ENOSPC, libc::EDQUOT, libc::EROFS] {
        let fixture = Fixture::new("failed-install");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        hooks::on("parent-dir-sync", move || {
            Err(io::Error::from_raw_os_error(code))
        });
        for retry in [false, true] {
            let failure = try_save(&mut doc).unwrap_err();
            assert_eq!(
                crate::pilot_edit::store_error(failure).user_reason,
                Some(crate::engine::UserReason::PublicationUncertain)
            );
            assert!(doc.state().dirty && doc.snapshot().pending_publish.is_some());
            assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
            if !retry {
                assert_eq!(
                    fs::read(&doc.take_kept_originals()[0].kept).unwrap(),
                    ORIGINAL
                );
            }
        }
        drop(doc);
        let mut doc = fixture.reopen();
        assert!(doc.state().dirty && doc.snapshot().pending_publish.is_some());
        append(&mut doc, EDIT_B);
        hooks::clear();
        assert_saved(&save(&mut doc));
        assert_eq!(fs::read(book).unwrap(), concat(&[ORIGINAL, EDIT_A, EDIT_B]));
        assert!(!doc.state().dirty && doc.snapshot().pending_publish.is_none());
    }
}

#[cfg(unix)]
#[test]
fn publication_flush_failure_cannot_mask_a_proven_external_change() {
    let fixture = Fixture::new("equal-length-writer");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    hooks::on("parent-dir-sync", || {
        Err(io::Error::from_raw_os_error(libc::EIO))
    });
    assert!(matches!(
        try_save(&mut doc),
        Err(StoreError::Publication(_))
    ));
    let ours = concat(&[ORIGINAL, EDIT_A]);
    let mut theirs = ours.clone();
    theirs[12] ^= 1;
    fs::write(&book, &theirs).unwrap();
    let result = try_save(&mut doc);
    hooks::clear();
    assert!(
        matches!(result, Ok(SaveResult::Conflict { .. })),
        "{result:?}"
    );
    assert!(doc.state().dirty && doc.snapshot().pending_publish.is_none());
    assert_eq!(fs::read(book).unwrap(), theirs);
    assert_eq!(current_bytes(&doc), ours);
}

#[cfg(unix)]
#[test]
fn publication_flush_precedes_the_last_proof_and_skips_empty_reservations() {
    for point in ["s3-reserved", "s4-replaced"] {
        let (fixture, book) = drill("retry", "save", point);
        let path = book.clone();
        hooks::on("parent-dir-sync", move || fs::write(&path, EXTERNAL));
        let doc = fixture.reopen();
        hooks::clear();
        assert!(doc.state().dirty);
        assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
        assert_eq!(
            fs::read(book).unwrap(),
            if point == "s3-reserved" {
                ORIGINAL
            } else {
                EXTERNAL
            }
        );
    }
}

#[cfg(unix)]
#[test]
fn publication_flush_of_cleanup_or_on_an_unsupported_folder_does_not_fail_save() {
    for code in [libc::EINVAL, libc::ENOTSUP, libc::EACCES] {
        let fixture = Fixture::new("cleanup");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let mut first = true;
        hooks::on("parent-dir-sync", move || {
            Err(io::Error::from_raw_os_error(
                if std::mem::take(&mut first) {
                    code
                } else {
                    libc::EIO
                },
            ))
        });
        assert_saved(&save(&mut doc));
        hooks::clear();
        assert_eq!(fs::read(book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    }
}

#[cfg(unix)]
#[test]
fn publication_flush_failure_allows_save_as_elsewhere() {
    let fixture = Fixture::new("another-drive");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    hooks::on("parent-dir-sync", || {
        Err(io::Error::from_raw_os_error(libc::EIO))
    });
    assert!(try_save(&mut doc).is_err());
    assert!(doc.state().dirty);
    let mut first = true;
    hooks::on("parent-dir-sync", move || {
        if std::mem::take(&mut first) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        Ok(())
    });
    let copy = fixture.base.join("Elsewhere.pdf");
    assert_saved(&save_as(&mut doc, &copy).unwrap());
    hooks::clear();
    assert!(
        !doc.state().dirty,
        "the other drive still waits, the new file is saved"
    );
    assert!(!doc.snapshot().is_settled());
    drop(doc);
    let doc = fixture.reopen();
    assert!(!doc.state().dirty);
    assert_eq!(
        doc.snapshot().destination.as_deref(),
        Some(resolved(&copy).as_str())
    );
    assert_eq!(fs::read(copy).unwrap(), concat(&[ORIGINAL, EDIT_A]));
}

/// Files of a document directory other than the manifest, sorted.
fn store_files(fixture: &Fixture) -> Vec<String> {
    let mut names: Vec<_> = super::fsio::list(&fixture.doc_dir())
        .unwrap()
        .into_iter()
        .filter(|name| name != manifest::MANIFEST_NAME)
        .collect();
    names.sort();
    names
}

#[test]
fn mutation_committed_before_directory_sync_failed_keeps_old_files() {
    let fixture = Fixture::new("mutation-sync");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let rewrite = || {
        Mutation::new(Change::Rewrite {
            source: Source::Path(&book),
            imported: false,
            open_only: false,
            destination: None,
        })
    };
    let first = doc.mutate(None, rewrite()).unwrap();
    let MutationResult::Committed(first) = first else {
        panic!("the first revision did not commit: {first:?}");
    };
    let second = doc.mutate(Some(first.id), rewrite()).unwrap();
    let MutationResult::Committed(second) = second else {
        panic!("the second revision did not commit: {second:?}");
    };

    hooks::on("atomic-directory-sync", || {
        Err(io::Error::other(drill::Forced))
    });
    let result = doc.mutate(Some(second.id), rewrite());
    hooks::clear();

    let MutationResult::Committed(current) = result.unwrap() else {
        panic!("the revision on disk was not reported as committed");
    };
    assert_eq!(doc.state().current, Some(current.clone()));
    assert!(fixture.doc_dir().join(first.file).is_file());
    drop(doc);
    assert_eq!(fixture.reopen().state().current, Some(current));
}

/// The new manifest got its name, and then neither the folder nor the file answers: nobody can say whether
/// the change is there. A commit refused before that is proven to have changed nothing.
#[test]
fn a_change_the_disk_no_longer_shows_is_uncertain_and_a_refused_one_is_not() {
    let fixture = Fixture::new("manifest-lost");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    // The first edit also takes in the original, a commit of its own.
    append(&mut doc, EDIT_B);
    let expected = doc.state().current.map(|current| current.id);
    let change = || Mutation::new(Change::Append(EDIT_A));

    hooks::on("commit", || Err(io::Error::other(drill::Forced)));
    let refused = doc.mutate(expected, change());
    hooks::clear();
    assert!(matches!(refused, Err(StoreError::Io(_))), "{refused:?}");

    let path = fixture.doc_dir().join(manifest::MANIFEST_NAME);
    let (shown, away) = (path.clone(), path.with_extension("away"));
    let hidden = away.clone();
    hooks::on("atomic-directory-sync", move || {
        fs::rename(&shown, &hidden)?;
        Err(io::Error::other(drill::Forced))
    });
    let lost = doc.mutate(expected, change());
    hooks::clear();
    assert!(matches!(lost, Err(StoreError::Uncertain(_))), "{lost:?}");
    let next = doc.mutate(expected, change());
    assert!(matches!(next, Err(StoreError::Uncertain(_))), "{next:?}");
    drop(doc);

    fs::rename(away, path).unwrap();
    let landed = fixture.reopen().state().current.map(|current| current.id);
    assert_ne!(landed, expected, "the change had landed");
}

#[test]
fn save_as_requires_the_document_format_before_committing_edits() {
    let fixture = Fixture::new("save-as-format");
    let source = fixture.file("source.pdf", ORIGINAL);
    let wrong = fixture.file("other.DJVU", EXTERNAL);
    let mut doc = fixture.open_from(&source);
    let before = fs::read(fixture.doc_dir().join(manifest::MANIFEST_NAME)).unwrap();
    assert!(matches!(
        doc.save(SaveOptions {
            expected: doc.state().current.as_ref().map(|rev| rev.id),
            commit: Some(Mutation::new(Change::Append(EDIT_A))),
            save_as: Some(&wrong),
            ..SaveOptions::default()
        }),
        Err(StoreError::Invalid(_))
    ));
    assert_eq!(fs::read(&wrong).unwrap(), EXTERNAL);
    assert_eq!(
        fs::read(fixture.doc_dir().join(manifest::MANIFEST_NAME)).unwrap(),
        before
    );

    let no_extension = fixture.files.join("copy");
    assert!(matches!(
        save_as(&mut doc, &no_extension),
        Err(StoreError::ReservedTarget(_))
    ));
    assert!(!no_extension.exists());
    let copy = fixture.files.join("copy.PDF");
    assert!(matches!(
        save_as(&mut doc, &copy),
        Ok(SaveResult::Saved { .. })
    ));
    assert_eq!(fs::read(copy).unwrap(), ORIGINAL);
}

#[cfg(unix)]
#[test]
fn save_as_refuses_a_non_utf8_filename() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let fixture = Fixture::new("save-as-non-utf8");
    let source = fixture.file("source.pdf", ORIGINAL);
    let target = fixture.files.join(OsStr::from_bytes(b"copy-\xff.pdf"));
    let mut doc = fixture.open_from(&source);
    assert!(matches!(
        save_as(&mut doc, &target),
        Err(StoreError::Invalid(_))
    ));
    assert_eq!(fixture.beside(), ["source.pdf"]);
}

#[test]
fn an_edit_saves_exactly_once_and_reopens_clean() {
    let fixture = Fixture::new("save");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    assert!(!doc.state().dirty);
    assert!(
        doc.state().current.is_none(),
        "nothing is copied before an edit"
    );
    let edited = append(&mut doc, EDIT_A);
    assert!(doc.state().dirty);
    assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
    assert_saved(&save(&mut doc));
    assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    assert_eq!(fixture.beside(), ["Book.pdf"]);
    let state = doc.state();
    assert!(!state.dirty);
    assert_eq!(state.current.as_ref().unwrap().id, edited.id);
    // A second Save has nothing to write: the file is not touched again.
    let fact = witness::path_fact(&book).unwrap();
    assert_saved(&save(&mut doc));
    assert_eq!(witness::path_fact(&book).unwrap(), fact);
    drop(doc);
    let reopened = fixture.reopen();
    assert!(!reopened.state().dirty);
    assert_eq!(current_bytes(&reopened), concat(&[ORIGINAL, EDIT_A]));
}

#[test]
fn undo_returns_to_the_destination_and_redo_to_the_edit() {
    let fixture = Fixture::new("undo");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let first = append(&mut doc, EDIT_A);
    doc.retain(&[1]).unwrap();
    let second = append(&mut doc, EDIT_B);
    doc.retain(&[1, first.id]).unwrap();
    assert_eq!(
        doc.restore(Some(second.id), first.id, DraftsAfter::Clear, None)
            .unwrap(),
        RestoreResult::Committed(Some(first.clone()))
    );
    assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
    let original = doc
        .state()
        .history
        .iter()
        .find_map(|revision| {
            revision
                .as_file()
                .filter(|revision| revision.id == 1)
                .cloned()
        })
        .expect("revision 1 has a file of its own");
    assert_eq!(
        doc.restore(Some(first.id), 1, DraftsAfter::Clear, None)
            .unwrap(),
        RestoreResult::Committed(Some(original))
    );
    assert_eq!(current_bytes(&doc), ORIGINAL);
}

#[test]
fn drafts_belong_to_their_revision() {
    let fixture = Fixture::new("drafts");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let drafts = json!({"annotations": [{"id": "a1", "page": 1}]});
    assert_eq!(
        doc.set_drafts(None, Some(drafts.clone()), DraftGuard::default())
            .unwrap(),
        DraftResult::Stored(None)
    );
    assert!(doc.state().dirty);
    assert!(matches!(
        doc.set_drafts(Some(7), Some(json!({})), DraftGuard::default())
            .unwrap(),
        DraftResult::Stale { .. }
    ));
    drop(doc);
    assert_eq!(fixture.reopen().drafts().unwrap(), Some(drafts));
}

/// A20: a dirty edit, then another program changes the file. Save refuses, the file keeps the other
/// program's bytes, the edit stays dirty and available for Save As.
#[test]
fn a20_save_refuses_a_file_changed_elsewhere_and_keeps_the_edit() {
    let fixture = Fixture::new("a20");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    fs::write(&book, EXTERNAL).unwrap();
    assert!(matches!(
        save(&mut doc),
        SaveResult::Conflict {
            kept_original: None,
            ..
        }
    ));
    assert_eq!(fs::read(&book).unwrap(), EXTERNAL);
    assert_eq!(fixture.beside(), ["Book.pdf"]);
    assert!(doc.state().dirty);
    assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
    drop(doc);
    let mut doc = fixture.reopen();
    assert!(doc.state().dirty, "the refusal survives a restart");
    let copy = fixture.files.join("Book copy.pdf");
    assert_saved(&save_as(&mut doc, &copy).unwrap());
    assert_eq!(fs::read(&copy).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    assert_eq!(fs::read(&book).unwrap(), EXTERNAL);
}

fn drift_after_staging(folder: PathBuf, offset: u64, preserve_mtime: bool) {
    use std::io::{Read, Seek, SeekFrom, Write};

    hooks::on("s3-staged", move || {
        let stage = fs::read_dir(&folder)?
            .filter_map(Result::ok)
            .find(|entry| replace::is_sibling_temp_name(&entry.file_name().to_string_lossy()))
            .expect("staged PDF");
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(stage.path())?;
        let modified = file.metadata()?.modified()?;
        let fact = witness::metadata_fact(&file)?;
        let mut byte = [0];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut byte)?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&[byte[0] ^ 1])?;
        file.sync_all()?;
        drop(file);
        if preserve_mtime {
            // Model a volume where both writes land in the same timestamp tick.
            fs::OpenOptions::new()
                .write(true)
                .open(stage.path())?
                .set_modified(modified)?;
            assert_eq!(witness::path_fact(&stage.path())?, Some(fact));
        }
        Ok(())
    });
}

/// E130: the output changes after staging, without a change in length.
#[test]
fn same_size_staging_drift_never_replaces_the_original() {
    for preserve_mtime in [false, true] {
        let fixture = Fixture::new("stage-drift");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        drift_after_staging(fixture.files.clone(), 8, preserve_mtime);
        let result = save(&mut doc);
        hooks::clear();
        assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
        assert!(matches!(
            result,
            SaveResult::Conflict {
                kept_original: None,
                ..
            }
        ));
        assert!(doc.state().dirty);
        drop(doc);
        let mut doc = fixture.reopen();
        assert!(doc.state().dirty);
        assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
        assert_saved(&save(&mut doc));
        assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    }
}

#[test]
fn save_as_checks_the_last_partial_block_before_displacing_a_file() {
    let fixture = Fixture::new("stage-drift-as");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let copy = fixture.file("Copy.pdf", EXTERNAL);
    let mut doc = fixture.open_from(&book);
    let edit = vec![b'x'; witness::BLOCK_BYTES * 2];
    let revision = append(&mut doc, &edit);
    drift_after_staging(fixture.files.clone(), revision.length - 1, true);
    let result = save_as(&mut doc, &copy).unwrap();
    hooks::clear();
    assert_eq!(fs::read(&copy).unwrap(), EXTERNAL);
    assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
    assert!(matches!(
        result,
        SaveResult::Conflict {
            kept_original: None,
            ..
        }
    ));
    assert!(doc.state().dirty);
    assert_saved(&save_as(&mut doc, &copy).unwrap());
    assert_eq!(fs::read(&copy).unwrap(), concat(&[ORIGINAL, &edit]));
}

#[test]
fn save_as_respects_the_target_approved_at_the_picker() {
    for (existed, race) in [
        (false, Some("before-write")),
        (false, Some("s3-staged")),
        (false, Some("s4-checked")),
        (true, Some("s3-staged")),
        (true, None),
    ] {
        let fixture = Fixture::new("approved-save-as");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let target = fixture.files.join("Copy.pdf");
        let mut doc = fixture.open_from(&book);
        let expected = if existed {
            fs::write(&target, ORIGINAL).unwrap();
            Expected::Version(witness::path_fact(&target).unwrap().unwrap())
        } else {
            Expected::Missing
        };
        match race {
            Some("before-write") => fs::write(&target, EXTERNAL).unwrap(),
            Some(point) => {
                let target = target.clone();
                hooks::on(point, move || fs::write(&target, EXTERNAL));
            }
            None => {}
        }

        let result = doc.save(SaveOptions {
            commit: Some(Mutation::new(Change::Append(EDIT_A))),
            save_as: Some(&target),
            save_as_expected: expected,
            ..SaveOptions::default()
        });
        hooks::clear();
        let result = result.unwrap();
        let edited = concat(&[ORIGINAL, EDIT_A]);
        assert!(doc.snapshot().pending_publish.is_none());
        assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
        assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
        if race.is_some() {
            assert!(matches!(result, SaveResult::Conflict { .. }), "{result:?}");
            assert_eq!(fs::read(&target).unwrap(), EXTERNAL);
            drop(doc);
            let mut doc = fixture.reopen();
            assert!(doc.state().dirty);
            assert_eq!(current_bytes(&doc), edited);
            let retry = fixture.files.join("Retry.pdf");
            let result = doc
                .save(SaveOptions {
                    expected: doc.state().current.map(|current| current.id),
                    save_as: Some(&retry),
                    save_as_expected: Expected::Missing,
                    ..SaveOptions::default()
                })
                .unwrap();
            assert_saved(&result);
            assert_eq!(fs::read(retry).unwrap(), edited);
        } else {
            assert_saved(&result);
            assert_eq!(fs::read(&target).unwrap(), edited);
        }
    }
}

/// Refuses the named ways to move a file to a missing name with an error unrelated to hard links: `EROFS`, as
/// a writable FUSE volume without them answers, or `ERROR_WRITE_PROTECT` on Windows.
fn refuse_moves(points: &[&str]) {
    for point in points {
        hooks::on(point, || {
            let read_only = if cfg!(windows) { 19 } else { 30 };
            Err(io::Error::from_raw_os_error(read_only))
        });
    }
}

/// Whatever a volume answers to a hard link or an exclusive rename, a Save replaces the file and leaves
/// nothing beside it, with and without the exchange.
#[test]
fn a_save_works_whatever_a_volume_answers_to_links_and_exclusive_renames() {
    for exchange in [true, false] {
        for points in [
            &["move-write-through"][..],
            &["move-write-through", "move-hard-link"],
            &[
                "move-write-through",
                "move-hard-link",
                "move-exclusive-rename",
            ],
        ] {
            let fixture = Fixture::new("unlisted-refusal");
            let book = fixture.file("Book.pdf", ORIGINAL);
            let mut doc = fixture.open_from(&book);
            append(&mut doc, EDIT_A);
            if !exchange {
                hooks::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
            }
            refuse_moves(points);
            let state = doc.state();
            let saved = doc.save(SaveOptions {
                expected: state.current.as_ref().map(|current| current.id),
                byte_revision: Some(state.byte_revision),
                ..SaveOptions::default()
            });
            hooks::clear();
            let case = format!("{points:?}, exchange: {exchange}");
            assert!(
                matches!(saved, Ok(SaveResult::Saved { .. })),
                "{case}: {saved:?}"
            );
            assert_eq!(
                fs::read(&book).unwrap(),
                concat(&[ORIGINAL, EDIT_A]),
                "{case}"
            );
            assert_eq!(fixture.beside(), ["Book.pdf"], "{case}");
        }
    }
}

/// The same volume, when the new file cannot take the name: the original is back under its name right after
/// the failed Save, or at the latest after the Discard.
#[test]
fn a_failed_save_puts_the_original_back_whatever_the_volume_answers() {
    for at_once in [true, false] {
        let fixture = Fixture::new("unlisted-put-back");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        hooks::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
        refuse_moves(&[
            "move-write-through",
            "move-hard-link",
            "move-exclusive-rename",
        ]);
        if at_once {
            hooks::on("s4-displaced", || Err(io::Error::other(drill::Forced)));
        } else {
            refuse_moves(&["move-plain-rename"]);
        }
        let state = doc.state();
        let saved = doc.save(SaveOptions {
            expected: state.current.as_ref().map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        assert!(saved.is_err(), "at once: {at_once}, {saved:?}");
        assert_eq!(book.exists(), at_once);
        // The volume still refuses links and exclusive renames when the reader discards.
        hooks::on("move-plain-rename", || Ok(()));
        let discarded = doc.remove();
        hooks::clear();
        discarded.unwrap();
        assert_eq!(fs::read(&book).unwrap(), ORIGINAL, "at once: {at_once}");
        assert_eq!(fixture.beside(), ["Book.pdf"], "at once: {at_once}");
    }
}

/// Windows has no flush of a folder, so the rename itself has to bring the name to the disk, before the old
/// version goes and before the Save is written down as done.
#[cfg(windows)]
#[test]
fn a_name_is_on_the_disk_before_the_old_version_goes() {
    use std::{cell::RefCell, rc::Rc};
    for (save_as, fails) in [(false, false), (true, false), (false, true)] {
        let case = format!("save as: {save_as}, fails: {fails}");
        let fixture = Fixture::new("name-on-disk");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let target = fixture
            .files
            .join(if save_as { "Copy.pdf" } else { "Book.pdf" });
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let steps = Rc::new(RefCell::new(Vec::new()));
        for step in [
            "s4-displaced",
            "move-write-through",
            "move-hard-link",
            "move-plain-rename",
            "s4-replaced",
            "s5-before-acknowledge",
        ] {
            let (steps, hidden) = (steps.clone(), publication::displaced_path(&target));
            hooks::on(step, move || {
                steps.borrow_mut().push((step, hidden.exists()));
                if fails && step == "s4-displaced" {
                    return Err(io::Error::other(drill::Forced));
                }
                Ok(())
            });
        }
        let state = doc.state();
        let saved = doc.save(SaveOptions {
            expected: state.current.map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            save_as: save_as.then_some(target.as_path()),
            save_as_expected: Expected::Missing,
            ..SaveOptions::default()
        });
        hooks::clear();
        assert_eq!(saved.is_err(), fails, "{case}: {saved:?}");
        // With each step: whether the old version still has its hidden name.
        let expected: &[(&str, bool)] = match (save_as, fails) {
            (false, false) => &[
                ("s4-displaced", true),
                ("move-write-through", true),
                ("s4-replaced", true),
                ("s5-before-acknowledge", false),
            ],
            (true, _) => &[
                ("move-write-through", false),
                ("s4-replaced", false),
                ("s5-before-acknowledge", false),
            ],
            (false, true) => &[("s4-displaced", true), ("move-write-through", true)],
        };
        assert_eq!(*steps.borrow(), expected, "{case}");
        let bytes = if fails {
            ORIGINAL.to_vec()
        } else {
            concat(&[ORIGINAL, EDIT_A])
        };
        assert_eq!(fs::read(&target).unwrap(), bytes, "{case}");
    }
}

#[cfg(windows)]
#[test]
fn a_rename_written_through_never_replaces_and_is_never_repeated_blindly() {
    use super::fsio::move_to_missing;
    let fixture = Fixture::new("write-through");
    let source = fixture.file("Source.pdf", ORIGINAL);
    let target = fixture.files.join("Target.pdf");
    hooks::on("move-hard-link", || panic!("a second move"));

    // Another program takes the name just before the call.
    let taken = target.clone();
    hooks::on("move-write-through", move || fs::write(&taken, EXTERNAL));
    let refused = move_to_missing(&source, &target, false).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&target).unwrap(), EXTERNAL);
    assert_eq!(fs::read(&source).unwrap(), ORIGINAL);
    fs::remove_file(&target).unwrap();

    // A share moves the file and then answers that the connection is gone, or that access is denied.
    for code in [64, 5] {
        let (from, to) = (source.clone(), target.clone());
        hooks::on("move-write-through", move || {
            fs::rename(&from, &to)?;
            Err(io::Error::from_raw_os_error(code))
        });
        let unclear = move_to_missing(&source, &target, false).unwrap_err();
        assert_eq!(unclear.raw_os_error(), Some(code));
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), ORIGINAL);
        fs::rename(&target, &source).unwrap();
    }
    hooks::clear();
}

#[test]
fn moving_a_missing_file_reports_it_missing() {
    let fixture = Fixture::new("move-missing");
    let target = fixture.files.join("Target.pdf");
    let moved = super::fsio::move_to_missing(&fixture.files.join("Gone.pdf"), &target, false);
    assert_eq!(moved.unwrap_err().kind(), io::ErrorKind::NotFound);
    assert!(!target.exists());
}

#[test]
fn moving_to_a_missing_name_without_hard_links_never_replaces() {
    use super::fsio::move_to_missing;

    let fixture = Fixture::new("exclusive-rename");
    let folder = fixture.files.join("a".repeat(120)).join("b".repeat(120));
    fs::create_dir_all(&folder).unwrap();
    let source = folder.join("Source.pdf");
    let target = folder.join("Target.pdf");
    let (cross_device, unsupported, read_only) = if cfg!(windows) {
        (17, 50, 19)
    } else {
        (18, 22, 30)
    };
    for (link, exclusive) in [
        (cross_device, None),
        (cross_device, Some(unsupported)),
        (read_only, None),
        (read_only, Some(read_only)),
    ] {
        fs::write(&source, ORIGINAL).unwrap();
        fs::write(&target, EXTERNAL).unwrap();
        for step in ["move-write-through", "move-hard-link"] {
            hooks::on(step, move || Err(io::Error::from_raw_os_error(link)));
        }
        if let Some(code) = exclusive {
            hooks::on("move-exclusive-rename", move || {
                Err(io::Error::from_raw_os_error(code))
            });
        }
        let refused = move_to_missing(&source, &target, false);
        assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), EXTERNAL);
        fs::remove_file(&target).unwrap();
        let moved = move_to_missing(&source, &target, false);
        hooks::clear();

        moved.unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), ORIGINAL);
    }
}

#[test]
fn save_as_works_when_the_volume_lacks_hard_links_and_exclusive_rename() {
    #[cfg(windows)]
    let link_errors = [17];
    // Cross-device, and a FUSE drive without a link call.
    #[cfg(not(windows))]
    let link_errors = [libc::EXDEV, libc::ENOSYS];
    for link_error in link_errors {
        let fixture = Fixture::new(&format!("save-as-rename-fallback-{link_error}"));
        let book = fixture.file("Book.pdf", ORIGINAL);
        let target = fixture.files.join("Copy.pdf");
        let mut doc = fixture.open_from(&book);
        for step in ["move-write-through", "move-hard-link"] {
            hooks::on(step, move || Err(io::Error::from_raw_os_error(link_error)));
        }
        hooks::on("move-exclusive-rename", || {
            let unsupported = if cfg!(windows) { 50 } else { 22 };
            Err(io::Error::from_raw_os_error(unsupported))
        });
        let result = doc.save(SaveOptions {
            commit: Some(Mutation::new(Change::Append(EDIT_A))),
            save_as: Some(&target),
            save_as_expected: super::publication::Expected::Missing,
            ..SaveOptions::default()
        });
        hooks::clear();

        assert_saved(&result.unwrap());
        assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
        assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
    }
}

#[test]
fn save_as_preserves_a_new_version_displaced_after_the_last_check() {
    let fixture = Fixture::new("late-save-as-version");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.file("Copy.pdf", ORIGINAL);
    let expected = witness::path_fact(&target).unwrap().unwrap();
    let mut doc = fixture.open_from(&book);
    let racing = target.clone();
    hooks::on("s4-checked", move || fs::write(&racing, EXTERNAL));

    let result = doc.save(SaveOptions {
        commit: Some(Mutation::new(Change::Append(EDIT_A))),
        save_as: Some(&target),
        save_as_expected: super::publication::Expected::Version(expected),
        ..SaveOptions::default()
    });
    hooks::clear();

    let SaveResult::Saved {
        kept_original: Some(kept),
        ..
    } = result.unwrap()
    else {
        panic!("Save As did not keep the displaced version");
    };
    assert_eq!(kept.kept.file_name().unwrap(), "Copy (original).pdf");
    assert_eq!(fs::read(&kept.kept).unwrap(), EXTERNAL);
    assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    assert!(doc.snapshot().pending_publish.is_none());
    assert_eq!(
        fixture.beside(),
        ["Book.pdf", "Copy (original).pdf", "Copy.pdf"]
    );
}

/// A20, race: another program rewrites the file after the check accepted it and before the replacement.
/// Its bytes are kept beside the file as "(original)" and the result names that file.
#[test]
fn a20_bytes_written_during_the_replacement_are_kept_as_original() {
    for (exchange, has_ids) in [(true, true), (false, true), (true, false), (false, false)] {
        let fixture = Fixture::new("a20-race");
        if !has_ids {
            hooks::no_file_ids();
        }
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let racing = book.clone();
        hooks::on("s4-checked", move || {
            fs::remove_file(&racing)?;
            fs::write(&racing, EXTERNAL)
        });
        if !exchange {
            hooks::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
        }
        let result = save(&mut doc);
        hooks::clear();
        let SaveResult::Saved {
            kept_original: Some(kept),
            ..
        } = &result
        else {
            panic!("the racing bytes were not kept: {result:?}");
        };
        assert_eq!(kept.kept.file_name().unwrap(), "Book (original).pdf");
        assert_eq!(fs::read(&kept.kept).unwrap(), EXTERNAL);
        assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
        assert_eq!(fixture.beside(), ["Book (original).pdf", "Book.pdf"]);
    }
}

/// A volume without file ids gives nothing to compare two names by. A Save, a Save As over a file and a Save
/// after a move that was cut between its link and its removal leave nothing beside the files there either.
#[test]
fn a_volume_without_file_ids_gets_no_extra_copy() {
    for (exchange, has_ids) in [(true, true), (false, true), (true, false), (false, false)] {
        let fixture = Fixture::new("no-ids");
        if !has_ids {
            hooks::no_file_ids();
        }
        if !exchange {
            hooks::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
        }
        let book = fixture.file("Book.pdf", ORIGINAL);
        let copy = fixture.file("Copy.pdf", EXTERNAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        assert_saved(&save(&mut doc));
        assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
        append(&mut doc, EDIT_B);
        if fs::hard_link(&book, publication::displaced_path(&book)).is_ok() {
            assert_saved(&save(&mut doc));
            assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
        }
        assert_saved(&save_as(&mut doc, &copy).unwrap());
        assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
        let whole = concat(&[ORIGINAL, EDIT_A, EDIT_B]);
        assert_eq!(fs::read(&copy).unwrap(), whole);
        // A version that an earlier Save left aside is not the file at the name.
        let left = publication::displaced_path(&copy);
        fs::write(&left, EXTERNAL).unwrap();
        append(&mut doc, EDIT_A);
        assert_saved(&save(&mut doc));
        hooks::clear();
        let kept = fixture.files.join("Copy (original).pdf");
        assert_eq!(fs::read(&kept).unwrap(), EXTERNAL);
        assert_eq!(
            fixture.beside(),
            ["Book.pdf", "Copy (original).pdf", "Copy.pdf"]
        );
    }
}

/// A journal whose destination became a file of another program, on a volume without file ids: the backup is
/// the only copy of the replaced version.
#[test]
fn a_replacement_journal_keeps_its_backup_while_nothing_proves_the_destination() {
    let fixture = Fixture::new("journal-no-ids");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let backup = fixture.file("Book.pdf.bak-0123456789abcdef", ORIGINAL);
    let source = fixture.file("source", EDIT_A);
    let snapshot = |path: &Path| replace::snapshot_json(&replace::capture(path).unwrap());
    let journal = json!({
        "version": 1, "sourcePath": source, "destinationPath": book, "backupPath": backup,
        "destinationSnapshot": snapshot(&backup), "sourceSnapshot": snapshot(&source),
    });
    fs::write(replace::journal_path(&book), journal.to_string()).unwrap();
    fs::write(&book, EXTERNAL).unwrap();
    hooks::no_file_ids();
    let recovered = replace::recover(&book);
    hooks::clear();
    assert!(recovered.is_err());
    assert_eq!(fs::read(&backup).unwrap(), ORIGINAL);
    assert_eq!(fs::read(&book).unwrap(), EXTERNAL);
}

/// A21: Save As to the protected signed original, by any spelling, is refused before any effect; a plain
/// Save asks for Save As; a cancelled picker never reaches the store; Save As elsewhere publishes.
#[test]
fn a21_save_as_keeps_the_edit_and_never_replaces_a_signed_original() {
    let fixture = Fixture::new("a21");
    let signed_pdf = fixture.file("Signed.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&signed_pdf);
    doc.protect_signed_original(&signed_pdf).unwrap();
    append(&mut doc, EDIT_A);
    let before = doc.state();
    assert_eq!(save(&mut doc), SaveResult::NeedsSaveAs);
    let mut spellings = vec![
        signed_pdf.clone(),
        fixture.files.join(".").join("Signed.pdf"),
    ];
    if cfg!(any(windows, target_vendor = "apple")) {
        spellings.push(fixture.files.join("SIGNED.PDF"));
    }
    let linked = fixture.files.join("Linked.pdf");
    if fs::hard_link(&signed_pdf, &linked).is_ok() {
        spellings.push(linked.clone());
    }
    for target in &spellings {
        assert!(
            matches!(save_as(&mut doc, target), Err(StoreError::SignedOriginal)),
            "{}",
            target.display()
        );
    }
    for target in [
        fixture.store.root().join("documents").join("inside.pdf"),
        PathBuf::from("relative.pdf"),
        fixture.files.join("notes.txt"),
    ] {
        assert!(matches!(
            save_as(&mut doc, &target),
            Err(StoreError::ReservedTarget(_))
        ));
    }
    // Each refusal, like a cancelled picker, left the document exactly as it was.
    assert_eq!(doc.state(), before);
    assert_eq!(fs::read(&signed_pdf).unwrap(), ORIGINAL);
    let copy = fixture.files.join("Signed edited.pdf");
    assert_saved(&save_as(&mut doc, &copy).unwrap());
    assert_eq!(fs::read(&copy).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    assert_eq!(fs::read(&signed_pdf).unwrap(), ORIGINAL);
    assert!(doc.state().protected_original.is_none());
    assert!(signed::read(fixture.store.root(), "doc").is_none());
    assert_eq!(doc.state().destination, Some(resolved(&copy)));
    append(&mut doc, EDIT_B);
    assert_saved(&save(&mut doc));
    assert_eq!(
        fs::read(&copy).unwrap(),
        concat(&[ORIGINAL, EDIT_A, EDIT_B])
    );
}

#[test]
fn a_protection_record_survives_a_restart() {
    let fixture = Fixture::new("signed");
    let signed_pdf = fixture.file("Signed.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&signed_pdf);
    doc.protect_signed_original(&signed_pdf).unwrap();
    drop(doc);
    let mut doc = fixture.reopen();
    append(&mut doc, EDIT_A);
    assert_eq!(save(&mut doc), SaveResult::NeedsSaveAs);
    assert!(matches!(
        save_as(&mut doc, &signed_pdf),
        Err(StoreError::SignedOriginal)
    ));
}

/// What 0.1.637 keeps of a new document that was never saved, and the record it writes at its next start by
/// the name it suggests.
fn new_document_of_the_old_app(fixture: &Fixture, suggested: &Path) -> DocumentDirectory {
    let dir = fixture.doc_dir();
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("r1.pdf"), ORIGINAL).unwrap();
    let manifest = json!({
        "version": 1, "ext": "pdf", "next": 2, "history": [],
        "current": {
            "id": 1, "file": "r1.pdf", "length": ORIGINAL.len(),
            "textIdentity": "ti1:0b7c2d1e-1111-4222-8333-444455556666",
        },
    });
    fs::write(dir.join(manifest::MANIFEST_NAME), manifest.to_string()).unwrap();
    record_without_a_file(fixture, suggested);
    fixture.reopen()
}

/// The old app's record for a name where it found no file.
fn record_without_a_file(fixture: &Fixture, path: &Path) {
    let records = fixture.store.root().join(signed::DIR);
    fs::create_dir_all(&records).unwrap();
    let record = json!({
        "version": 1, "rawPath": path, "lookupPath": path,
        "realPath": null, "dev": null, "ino": null,
    });
    fs::write(records.join("doc.json"), record.to_string()).unwrap();
}

#[test]
fn a_new_document_of_the_old_app_takes_the_name_it_suggested() {
    let fixture = Fixture::new("suggested-name");
    let suggested = fixture.files.join("Scan.pdf");
    let mut doc = new_document_of_the_old_app(&fixture, &suggested);
    assert_eq!(save(&mut doc), SaveResult::NeedsSaveAs);
    assert_saved(&save_as(&mut doc, &suggested).unwrap());
    assert_eq!(fs::read(&suggested).unwrap(), ORIGINAL);
    assert_eq!(fixture.beside(), ["Scan.pdf"]);
    assert!(signed::read(fixture.store.root(), "doc").is_none());
    append(&mut doc, EDIT_A);
    assert_saved(&save(&mut doc));
    assert_eq!(fs::read(&suggested).unwrap(), concat(&[ORIGINAL, EDIT_A]));
}

/// The old app can keep a copy of a signed PDF whose drive is away in the same way. So the document takes the
/// name, but never the place of a file.
#[test]
fn a_document_that_may_come_from_a_signed_original_replaces_no_file() {
    let taken = |doc: &mut DocumentDirectory, target: &Path, case: &str| {
        let before = doc.state();
        let refused = save_as(doc, target);
        hooks::clear();
        assert!(matches!(refused, Err(StoreError::NameTaken)), "{case}");
        assert_eq!(fs::read(target).unwrap(), EXTERNAL, "{case}");
        let after = doc.state();
        assert!(after.dirty && after.destination.is_none(), "{case}");
        assert_eq!(after.current.unwrap().id, before.current.unwrap().id);
        assert!(doc.snapshot().pending_publish.is_none(), "{case}");
        assert_eq!(current_bytes(doc), ORIGINAL, "{case}");
    };
    // The file is there before the Save, or appears as late as it can.
    for case in [
        "there",
        "s4-checked",
        "move-hard-link",
        "move-exclusive-rename",
    ] {
        let fixture = Fixture::new("suggested-name-taken");
        let suggested = fixture.files.join("Scan.pdf");
        let mut doc = new_document_of_the_old_app(&fixture, &suggested);
        if case == "there" {
            fs::write(&suggested, EXTERNAL).unwrap();
        } else {
            if case == "move-exclusive-rename" {
                refuse_moves(&["move-hard-link"]);
            }
            let file = suggested.clone();
            hooks::on(case, move || fs::write(&file, EXTERNAL));
        }
        taken(&mut doc, &suggested, case);
        assert_eq!(fixture.beside(), ["Scan.pdf"], "{case}");
        // Also under another spelling of the folder, and after a restart.
        drop(doc);
        let mut doc = fixture.reopen();
        taken(&mut doc, &suggested, case);
        let link = fixture.base.join("link");
        if make_link(&fixture.files, &link) {
            taken(&mut doc, &link.join("Scan.pdf"), case);
        }
        let other = fixture.files.join("Other.pdf");
        assert_saved(&save_as(&mut doc, &other).unwrap());
        assert_eq!(fs::read(&other).unwrap(), ORIGINAL);
        assert_eq!(fs::read(&suggested).unwrap(), EXTERNAL);
    }
}

/// Such a volume could replace a file that appears at the last moment.
#[test]
fn a_suggested_name_is_refused_where_the_volume_cannot_create_without_replacing() {
    let fixture = Fixture::new("suggested-name-volume");
    let suggested = fixture.files.join("Scan.pdf");
    let mut doc = new_document_of_the_old_app(&fixture, &suggested);
    refuse_moves(&["move-hard-link", "move-exclusive-rename"]);
    let refused = save_as(&mut doc, &suggested);
    hooks::clear();
    assert!(
        matches!(refused, Err(StoreError::ReservedTarget(_))),
        "{refused:?}"
    );
    assert!(fixture.beside().is_empty());
    assert_saved(&save_as(&mut doc, &suggested).unwrap());
}

/// The app ends after the file is there and before the Save is written down as done.
#[test]
fn a_suggested_name_taken_before_a_crash_is_the_documents_own_file() {
    let fixture = Fixture::new("suggested-name-crash");
    let suggested = fixture.files.join("Scan.pdf");
    let mut doc = new_document_of_the_old_app(&fixture, &suggested);
    hooks::on("s5-before-acknowledge", || {
        Err(io::Error::other(drill::Forced))
    });
    let _ = save_as(&mut doc, &suggested);
    hooks::clear();
    drop(doc);
    let mut doc = fixture.reopen();
    assert_eq!(doc.state().destination, Some(resolved(&suggested)));
    append(&mut doc, EDIT_A);
    assert_saved(&save(&mut doc));
    assert_eq!(fs::read(&suggested).unwrap(), concat(&[ORIGINAL, EDIT_A]));
}

/// Windows can keep the record for a moment after the Save. The file the user has just created must not be
/// refused for it at the next start, while a protection written later counts.
#[test]
fn a_record_that_outlives_the_save_protects_nothing() {
    let fixture = Fixture::new("record-stays");
    let suggested = fixture.files.join("Scan.pdf");
    let record = || signed::read(fixture.store.root(), "doc");
    let mut doc = new_document_of_the_old_app(&fixture, &suggested);
    hooks::on("record-removal", || Err(io::Error::other(drill::Forced)));
    assert_saved(&save_as(&mut doc, &suggested).unwrap());
    drop(doc);
    assert!(record().is_some());
    // The second start cannot remove it either.
    let mut doc = fixture.reopen();
    hooks::clear();
    append(&mut doc, EDIT_A);
    assert_saved(&save(&mut doc));
    assert_eq!(fs::read(&suggested).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    drop(doc);
    let mut doc = fixture.reopen();
    assert!(record().is_none());
    doc.protect_signed_original(&suggested).unwrap();
    drop(doc);
    let mut doc = fixture.reopen();
    append(&mut doc, EDIT_B);
    assert_eq!(save(&mut doc), SaveResult::NeedsSaveAs);
    assert!(matches!(
        save_as(&mut doc, &suggested),
        Err(StoreError::SignedOriginal)
    ));
}

/// The new file is there by a hard link, and another program holds the staging name.
#[test]
fn a_staging_name_that_stays_after_the_save_is_removed_later() {
    for replaced in [false, true] {
        let fixture = Fixture::new("staging-stays");
        let suggested = fixture.files.join("Scan.pdf");
        let mut doc = new_document_of_the_old_app(&fixture, &suggested);
        for point in ["create-linked", "staged-removal"] {
            hooks::on(point, || Err(io::Error::other(drill::Forced)));
        }
        assert_saved(&save_as(&mut doc, &suggested).unwrap());
        hooks::clear();
        assert_eq!(fixture.beside().len(), 2);
        drop(doc);
        if replaced {
            let other = fixture.file("Other.pdf", EXTERNAL);
            fs::rename(other, &suggested).unwrap();
        }
        let doc = fixture.reopen();
        assert!(!doc.state().dirty);
        if replaced {
            // The staging name was the last one of the saved bytes.
            assert_eq!(fixture.beside(), ["Scan (original).pdf", "Scan.pdf"]);
            let kept = fixture.files.join("Scan (original).pdf");
            assert_eq!(fs::read(kept).unwrap(), ORIGINAL);
            assert_eq!(fs::read(&suggested).unwrap(), EXTERNAL);
        } else {
            assert_eq!(fixture.beside(), ["Scan.pdf"]);
            assert_eq!(fs::read(&suggested).unwrap(), ORIGINAL);
        }
    }
}

fn interrupted_cleanup(fixture: &Fixture) -> (PathBuf, PathBuf, Vec<manifest::PendingPublish>) {
    let suggested = fixture.files.join("Scan.pdf");
    let mut doc = new_document_of_the_old_app(fixture, &suggested);
    for point in ["create-linked", "staged-removal"] {
        hooks::on(point, || Err(io::Error::other(drill::Forced)));
    }
    assert_saved(&save_as(&mut doc, &suggested).unwrap());
    hooks::clear();
    let left = doc.snapshot().unsettled.clone().unwrap();
    let staged = PathBuf::from(left[0].temp.as_deref().unwrap());
    drop(doc);
    fs::rename(fixture.file("Other.pdf", EXTERNAL), &suggested).unwrap();
    (suggested, staged, left)
}

#[test]
fn a_directory_at_either_save_name_stays_in_place_with_the_record() {
    for at_staging in [true, false] {
        let fixture = Fixture::new("staging-directory");
        let (target, staged, left) = interrupted_cleanup(&fixture);
        let occupied = if at_staging { &staged } else { &target };
        fs::remove_file(occupied).unwrap();
        fs::create_dir(occupied).unwrap();
        let child = occupied.join("unrelated");
        fs::write(&child, EXTERNAL).unwrap();
        let doc = fixture.reopen();
        assert_eq!(fs::read(child).unwrap(), EXTERNAL);
        assert_eq!(doc.snapshot().unsettled.as_ref(), Some(&left));
        assert!(!fixture.files.join("Scan (original).pdf").exists());
        if !at_staging {
            assert_eq!(fs::read(staged).unwrap(), ORIGINAL);
        }
    }
}

#[test]
fn a_drive_refusing_the_staging_name_keeps_the_record() {
    let fixture = Fixture::new("staging-refused");
    let (target, staged, left) = interrupted_cleanup(&fixture);
    let refused = staged.clone();
    hooks::on("settle-apart", move || {
        hooks::hide_entry(&refused, io::ErrorKind::InvalidFilename);
        Ok(())
    });
    let doc = fixture.reopen();
    hooks::clear();
    assert_eq!(doc.snapshot().unsettled.as_ref(), Some(&left));
    assert_eq!(fs::read(staged).unwrap(), ORIGINAL);
    assert_eq!(fs::read(target).unwrap(), EXTERNAL);
}

/// Another program's file is at the destination, and the staging name is the last one of the saved bytes. While
/// the names are looked at, the drive stops to show the staging name, or a link to it takes the destination.
#[test]
fn a_staging_name_that_is_not_proved_gone_keeps_its_record() {
    for linked in [false, true] {
        let fixture = Fixture::new("staging-unread");
        let (suggested, staged, left) = interrupted_cleanup(&fixture);
        let (from, to) = (suggested.clone(), staged.clone());
        hooks::on("settle-apart", move || {
            if linked {
                fs::remove_file(&from)?;
                assert!(make_link(&to, &from));
            } else {
                hooks::hide_entry(&to, io::ErrorKind::Other);
            }
            Ok(())
        });
        if linked && !make_link(&staged, &fixture.files.join("probe")) {
            hooks::clear();
            return;
        }
        let _ = fs::remove_file(fixture.files.join("probe"));
        let doc = fixture.reopen();
        hooks::clear();
        assert_eq!(doc.snapshot().unsettled.as_ref(), Some(&left), "{linked}");
        assert_eq!(fs::read(&staged).unwrap(), ORIGINAL);
        drop(doc);
        if linked {
            fs::remove_file(&suggested).unwrap();
            fs::write(&suggested, EXTERNAL).unwrap();
        }
        let doc = fixture.reopen();
        assert!(doc.snapshot().unsettled.is_none());
        assert_eq!(fixture.beside(), ["Scan (original).pdf", "Scan.pdf"]);
        let kept = fixture.files.join("Scan (original).pdf");
        assert_eq!(fs::read(kept).unwrap(), ORIGINAL);
        assert_eq!(fs::read(&suggested).unwrap(), EXTERNAL);
    }
}

/// The user's file is then the one at the staging name, so it stays with its record.
#[test]
fn a_staging_name_a_link_leads_to_stays() {
    let fixture = Fixture::new("staging-linked");
    let suggested = fixture.files.join("Scan.pdf");
    let mut doc = new_document_of_the_old_app(&fixture, &suggested);
    for point in ["create-linked", "staged-removal"] {
        hooks::on(point, || Err(io::Error::other(drill::Forced)));
    }
    assert_saved(&save_as(&mut doc, &suggested).unwrap());
    hooks::clear();
    let left = doc.snapshot().unsettled.clone().unwrap();
    let staged = PathBuf::from(left[0].temp.as_deref().unwrap());
    // The old app would delete a staging file with the recorded witness.
    let fact = witness::path_fact(&staged).unwrap();
    assert!(!witness::same(fact.as_deref(), left[0].witness.as_deref()));
    drop(doc);
    fs::remove_file(&suggested).unwrap();
    if !make_link(&staged, &suggested) {
        return;
    }
    let doc = fixture.reopen();
    assert_eq!(fs::read(&staged).unwrap(), ORIGINAL);
    assert_eq!(fs::read(&suggested).unwrap(), ORIGINAL);
    assert_eq!(doc.snapshot().unsettled.as_ref(), Some(&left));
    drop(doc);
    fs::remove_file(&suggested).unwrap();
    fs::write(&suggested, EXTERNAL).unwrap();
    assert!(!fixture.reopen().state().dirty);
    assert_eq!(fixture.beside(), ["Scan (original).pdf", "Scan.pdf"]);
}

/// Another program can write into either file while the two are compared.
#[test]
fn a_file_that_changes_during_the_comparison_proves_nothing() {
    let fixture = Fixture::new("one-file-proof");
    let left = fixture.file("left", ORIGINAL);
    let right = fixture.file("right", ORIGINAL);
    hooks::no_file_ids();
    assert!(fsio::is_proved_same_file(&left, &right).unwrap());
    let longer = concat(&[ORIGINAL, EDIT_A]);
    let other = vec![b'x'; ORIGINAL.len()];
    for changed in [&left, &right] {
        for bytes in [&longer[..], &ORIGINAL[1..], &other[..]] {
            // Each file is read twice as the one that must not change.
            for at_read in 1..=4 {
                fs::write(changed, ORIGINAL).unwrap();
                let (path, new, mut reads) = (changed.clone(), bytes.to_vec(), 0);
                hooks::on("content-read", move || {
                    reads += 1;
                    if reads == at_read {
                        fs::write(&path, &new)?;
                    }
                    Ok(())
                });
                let found = fsio::is_proved_same_file(&left, &right);
                assert_eq!(fs::read(changed).unwrap(), bytes);
                // Other bytes that stand still by the end are another file.
                let is_other = bytes == other && matches!(found, Ok(false));
                assert!(found.is_err() || is_other, "{at_read}: {found:?}");
            }
        }
        hooks::clear();
        hooks::no_file_ids();
        fs::write(changed, ORIGINAL).unwrap();
    }
    hooks::clear();
}

#[test]
fn a_link_that_takes_a_name_during_the_comparison_proves_nothing() {
    for has_ids in [true, false] {
        let fixture = Fixture::new("one-file-link");
        let staged = fixture.file("staged", ORIGINAL);
        let target = fixture.files.join("target");
        if !make_link(&staged, &target) {
            return;
        }
        fs::remove_file(&target).unwrap();
        if fs::hard_link(&staged, &target).is_err() {
            return;
        }
        if !has_ids {
            hooks::no_file_ids();
        }
        assert!(fsio::is_proved_same_file(&staged, &target).unwrap());
        let (to, from) = (staged.clone(), target.clone());
        hooks::on("one-file-found", move || {
            fs::remove_file(&from)?;
            assert!(make_link(&to, &from));
            Ok(())
        });
        let found = fsio::is_proved_same_file(&staged, &target);
        hooks::clear();
        assert!(found.is_err(), "{found:?}");
        assert_eq!(fs::read(&staged).unwrap(), ORIGINAL);
        assert!(fs::symlink_metadata(&target).unwrap().is_symlink());
    }
}

#[test]
fn an_id_that_a_volume_repeats_does_not_make_two_files_one() {
    let fixture = Fixture::new("repeated-id");
    let left = fixture.file("left", ORIGINAL);
    let right = fixture.file("right", &concat(&[ORIGINAL, EDIT_A]));
    hooks::repeat_file_ids();
    let longer = fsio::is_proved_same_file(&left, &right);
    fs::write(&right, vec![b'x'; ORIGINAL.len()]).unwrap();
    let other = fsio::is_proved_same_file(&left, &right);
    let itself = fsio::is_proved_same_file(&left, &left);
    hooks::clear();
    assert!(!longer.unwrap() && !other.unwrap() && itself.unwrap());
}

/// Without ids and without the time of the last change nothing proves that two names are one file. The record
/// of a staging name that stayed still ends: both files stay.
#[test]
fn a_staging_name_nothing_can_prove_is_kept_beside_the_file() {
    let fixture = Fixture::new("staging-unproved");
    let suggested = fixture.files.join("Scan.pdf");
    let mut doc = new_document_of_the_old_app(&fixture, &suggested);
    for point in ["create-linked", "staged-removal"] {
        hooks::on(point, || Err(io::Error::other(drill::Forced)));
    }
    assert_saved(&save_as(&mut doc, &suggested).unwrap());
    hooks::clear();
    assert!(doc.snapshot().unsettled.is_some());
    drop(doc);
    hooks::no_file_ids();
    hooks::on("change-time", || Err(io::Error::other(drill::Forced)));
    let mut doc = fixture.reopen();
    assert!(doc.snapshot().unsettled.is_none());
    assert_eq!(fixture.beside(), ["Scan (original).pdf", "Scan.pdf"]);
    append(&mut doc, EDIT_A);
    assert_saved(&save(&mut doc));
    hooks::clear();
    assert_eq!(fs::read(&suggested).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    let kept = fixture.files.join("Scan (original).pdf");
    assert_eq!(fs::read(kept).unwrap(), ORIGINAL);
}

/// A file at the visible name counts as the kept one only when both are proved the same.
#[test]
fn a_kept_original_takes_the_next_name_beside_an_unproved_file() {
    let fixture = Fixture::new("kept-unproved");
    let target = fixture.files.join("Scan.pdf");
    let first = fixture.files.join("Scan (original).pdf");
    let second = fixture.files.join("Scan (original 2).pdf");
    let source = fixture.file("source", ORIGINAL);
    fs::write(&first, EXTERNAL).unwrap();
    hooks::no_file_ids();
    let kept = publication::keep_original_beside(&source, &target, None);
    hooks::clear();
    assert_eq!(kept.unwrap().kept, second);
    assert_eq!(fs::read(&first).unwrap(), EXTERNAL);
    // The name can be a link to the only copy of the bytes.
    fs::rename(&second, &source).unwrap();
    fs::remove_file(&first).unwrap();
    if make_link(&source, &first) {
        let kept = publication::keep_original_beside(&source, &target, None)
            .unwrap()
            .kept;
        assert_eq!(kept, second);
        assert_eq!(fs::read(&second).unwrap(), ORIGINAL);
        fs::rename(&second, &source).unwrap();
        fs::remove_file(&first).unwrap();
    }
    // A move a crash cut short after its link goes on.
    if fs::hard_link(&source, &first).is_ok() {
        let kept = publication::keep_original_beside(&source, &target, None)
            .unwrap()
            .kept;
        assert_eq!(kept, first);
        assert_eq!(fixture.beside(), ["Scan (original).pdf"]);
    }
}

/// No lock covers this name, so another app can take it until the last moment. Its file stays, on a volume with a
/// step that replaces nothing and on one without.
#[test]
fn a_kept_original_never_replaces_a_file_that_appears_at_the_last_moment() {
    for (point, refused) in [
        ("move-exclusive-rename", &["move-hard-link"][..]),
        (
            "move-plain-rename",
            &["move-hard-link", "move-exclusive-rename"],
        ),
    ] {
        let fixture = Fixture::new(&format!("kept-arrival-{point}"));
        let source = fixture.file("source", ORIGINAL);
        let first = fixture.files.join("Scan (original).pdf");
        refuse_moves(&["move-write-through"]);
        refuse_moves(refused);
        let arrival = first.clone();
        let is_there = std::cell::Cell::new(false);
        hooks::on(point, move || {
            if !is_there.replace(true) {
                fs::write(&arrival, EXTERNAL)?;
            }
            Ok(())
        });
        let kept =
            publication::keep_original_beside(&source, &fixture.files.join("Scan.pdf"), None);
        hooks::clear();
        let second = fixture.files.join("Scan (original 2).pdf");
        assert_eq!(kept.unwrap().kept, second, "{point}");
        assert_eq!(fs::read(&first).unwrap(), EXTERNAL, "{point}");
        assert_eq!(fs::read(&second).unwrap(), ORIGINAL, "{point}");
        assert_eq!(fixture.beside().len(), 2, "{point}");
    }
}

/// A kept version has two names for a moment, or an empty file at the new one. Another app can choose that one for a
/// Save As: it must neither lose its file after it was told that it is saved, nor take the last name of the version.
#[cfg(unix)]
#[test]
fn a_save_as_to_the_name_of_a_kept_original_waits_until_it_is_there_for_good() {
    for (point, refused) in [
        ("move-linked", &[][..]),
        ("kept-proved", &[]),
        (
            "move-reserved",
            &["move-hard-link", "move-exclusive-rename"],
        ),
    ] {
        let fixture = Fixture::new(&format!("kept-{point}"));
        let state = fixture.base.join("profile-copy");
        fs::create_dir(&state).unwrap();
        // Under another path the same locks are those of another process.
        let theirs = fixture.files.join("../profile-copy");
        super::name_locks::begin(&state);
        let book = fixture.file("Scan.pdf", ORIGINAL);
        let other = fixture.file("Other.pdf", ORIGINAL);
        let kept = fixture.files.join("Scan (original).pdf");
        let mut first = fixture.open_from(&book);
        append(&mut first, EDIT_A);
        // An earlier version that the first Save keeps, or has begun to.
        let displaced = publication::displaced_path(&book);
        fs::write(&displaced, EXTERNAL).unwrap();
        if point == "kept-proved" {
            fs::hard_link(&displaced, &kept).unwrap();
        }
        refuse_moves(refused);
        let second = fixture.base.join("second-profile");
        let is_saved = std::rc::Rc::new(std::cell::Cell::new(None));
        let (target, seen) = (kept.clone(), is_saved.clone());
        hooks::on(point, move || {
            if seen.get().is_some() || !target.exists() {
                return Ok(());
            }
            let (state, second) = (theirs.clone(), second.clone());
            let (other, target) = (other.clone(), target.clone());
            let save = std::thread::spawn(move || {
                super::name_locks::begin(&state);
                refuse_moves(refused);
                // Only the name itself can be in the way.
                drop(super::lease::lock_destination(&other).unwrap());
                let store = Store::open(&second).unwrap();
                let mut doc = elsewhere(&store, "second-doc", &other);
                let approved = witness::choice(&target).unwrap().unwrap();
                let current = doc.state();
                let saved = doc.save(SaveOptions {
                    expected: current.current.map(|version| version.id),
                    byte_revision: Some(current.byte_revision),
                    save_as: Some(&target),
                    save_as_expected: Expected::Version(approved),
                    ..SaveOptions::default()
                });
                matches!(saved, Ok(SaveResult::Saved { .. }))
            });
            seen.set(Some(save.join().unwrap()));
            Ok(())
        });
        let result = save(&mut first);
        hooks::clear();
        assert!(matches!(result, SaveResult::Saved { .. }), "{result:?}");
        assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
        let files = fixture.beside();
        let holds = |bytes: &[u8]| {
            let mut files = files.iter().map(|name| fixture.files.join(name));
            files.any(|file| fs::read(file).unwrap() == bytes)
        };
        assert!(holds(EXTERNAL), "{point}: the version is lost, {files:?}");
        if is_saved.get().unwrap() {
            let saved = concat(&[ORIGINAL, EDIT_B]);
            assert!(holds(&saved), "{point}: a saved file is lost, {files:?}");
        }
        assert_eq!(is_saved.get(), Some(false), "{point}");
        assert_eq!(fs::read(&kept).unwrap(), EXTERNAL, "{point}");
        assert_eq!(files.len(), 3, "{point}: {files:?}");
    }
}

#[cfg(unix)]
const KEEPS: &str = "EVB_TEST_KEEPS";
#[cfg(unix)]
const LIMITED: [&str; 3] = ["move-hard-link", "move-exclusive-rename", "s4-exchange"];

/// Saves Scan.pdf, beside which an earlier version waits for a name of its own.
#[cfg(unix)]
#[test]
fn keeping_child() {
    let Some(limited) = std::env::var_os(KEEPS) else {
        return;
    };
    let base = PathBuf::from(std::env::var_os(BASE_ENV).unwrap());
    super::name_locks::begin(&base.join("state"));
    let fixture = Fixture::at(base);
    let book = fixture.file("Scan.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    fs::write(publication::displaced_path(&book), EXTERNAL).unwrap();
    if limited == "yes" {
        refuse_moves(&LIMITED);
    }
    assert_saved(&save(&mut doc));
}

/// The other way round: a Save As has the lock of a free name and is about to take it, when another process looks
/// for the name of a version that it keeps. Its drive can answer it otherwise than the first one.
#[cfg(unix)]
#[test]
fn a_kept_original_leaves_a_name_to_the_save_as_that_has_its_lock() {
    for limited in ["yes", "no"] {
        let fixture = Fixture::new(&format!("kept-behind-{limited}"));
        super::name_locks::begin(&fixture.base.join("state"));
        let store = Store::open(&fixture.base.join("other-profile")).unwrap();
        let mut doc = elsewhere(&store, "other", &fixture.file("Other.pdf", ORIGINAL));
        let target = fixture.files.join("Scan (original).pdf");
        refuse_moves(&LIMITED);
        let (base, asked) = (fixture.base.clone(), std::cell::Cell::new(false));
        hooks::on("move-plain-rename", move || {
            if asked.replace(true) {
                return Ok(());
            }
            let child = Command::new(std::env::current_exe()?)
                .args(["--exact", "store::tests::keeping_child"])
                .env(KEEPS, limited)
                .env(BASE_ENV, &base)
                .output()?;
            assert!(child.status.success(), "{child:?}");
            Ok(())
        });
        let state = doc.state();
        let saved = doc.save(SaveOptions {
            expected: state.current.map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            save_as: Some(&target),
            save_as_expected: Expected::Missing,
            ..SaveOptions::default()
        });
        hooks::clear();
        assert_saved(&saved.unwrap());
        let read = |name: &str| fs::read(fixture.files.join(name)).ok();
        let names = fixture.beside();
        assert_eq!(read("Scan.pdf"), Some(concat(&[ORIGINAL, EDIT_A])));
        assert_eq!(
            read("Scan (original).pdf"),
            Some(concat(&[ORIGINAL, EDIT_B]))
        );
        assert_eq!(
            read("Scan (original 2).pdf"),
            Some(EXTERNAL.into()),
            "{names:?}"
        );
        assert_eq!(names.len(), 4, "{names:?}");
    }
}

/// A copy that is saved without a lock is there for others before its Save has ended. One of them can be in the
/// middle of its own Save then, with the file moved aside.
#[cfg(unix)]
#[test]
fn a_copy_without_a_lock_leaves_the_save_of_one_that_found_it_alone() {
    use std::sync::mpsc;
    const SOON: Duration = Duration::from_secs(60);
    let fixture = Fixture::new("fresh-found");
    let unusable = fixture.base.join("unusable");
    fs::write(&unusable, b"").unwrap();
    super::name_locks::begin(&unusable);
    let theirs = fixture.base.join("profile-copy");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    let (go_on, waits) = mpsc::channel::<()>();
    let waits = std::cell::RefCell::new(Some(waits));
    let (files, second) = (fixture.files.clone(), fixture.base.join("second-profile"));
    let other = std::rc::Rc::new(std::cell::RefCell::new(None));
    let started = other.clone();
    hooks::on("s4-replaced", move || {
        let Some(waits) = waits.borrow_mut().take() else {
            return Ok(());
        };
        let mut names = fsio::list(&files)?;
        names.retain(|name| name.starts_with("Book ("));
        let copy = files.join(&names[0]);
        let (theirs, second) = (theirs.clone(), second.clone());
        let (moved, is_moved) = mpsc::channel();
        *started.borrow_mut() = Some(std::thread::spawn(move || {
            super::name_locks::begin(&theirs);
            let store = Store::open(&second).unwrap();
            let mut doc = elsewhere(&store, "second-doc", &copy);
            foreign::no_exchange();
            hooks::on("s4-displaced", move || {
                moved.send(()).unwrap();
                let _ = waits.recv_timeout(SOON);
                Ok(())
            });
            let saved = save(&mut doc);
            hooks::clear();
            (copy, saved)
        }));
        is_moved.recv_timeout(SOON).unwrap();
        Ok(())
    });
    let saved = save_a_copy_of(&mut doc, &book);
    hooks::clear();
    let beside = fixture.beside();
    go_on.send(()).unwrap();
    let (copy, theirs) = other.borrow_mut().take().unwrap().join().unwrap();
    // The file is not there for this moment, so the first one cannot say that it is saved.
    assert!(!matches!(saved, Ok(SaveResult::Saved { .. })), "{saved:?}");
    assert!(doc.state().dirty);
    let displaced = publication::displaced_path(&copy);
    let displaced = displaced.file_name().unwrap().to_string_lossy();
    assert!(beside.iter().any(|name| *name == displaced), "{beside:?}");
    assert_saved(&theirs);
    let both = concat(&[ORIGINAL, EDIT_A, EDIT_B]);
    assert_eq!(fs::read(&copy).unwrap(), both);
    assert_eq!(fixture.beside().len(), 2, "{:?}", fixture.beside());
}

/// A server can give a new file the short name that was free when a Save As to it began.
#[test]
fn a_save_as_to_a_new_name_never_replaces_a_file_that_gets_it_at_the_last_moment() {
    let fixture = Fixture::new("alias-arrival");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.files.join("ANOTHE~1.PDF");
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    refuse_moves(&[
        "move-write-through",
        "move-hard-link",
        "move-exclusive-rename",
    ]);
    let arrival = target.clone();
    hooks::on("move-plain-rename", move || {
        if !arrival.exists() {
            fs::write(&arrival, EXTERNAL)?;
        }
        Ok(())
    });
    let state = doc.state();
    let result = doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        save_as: Some(&target),
        save_as_expected: Expected::Missing,
        ..SaveOptions::default()
    });
    hooks::clear();
    assert_eq!(fs::read(&target).unwrap(), EXTERNAL);
    let is_refused = matches!(result, Ok(SaveResult::Conflict { .. }));
    assert!(is_refused && doc.state().dirty, "{result:?}");
    assert_eq!(fixture.beside().len(), 2, "{:?}", fixture.beside());
    // The same name works on that volume while nobody else takes it.
    fs::remove_file(&target).unwrap();
    refuse_moves(&[
        "move-write-through",
        "move-hard-link",
        "move-exclusive-rename",
    ]);
    let result = save_as(&mut doc, &target);
    hooks::clear();
    assert_saved(&result.unwrap());
    assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
}

/// On that volume a crash can leave an empty file at the new name. The work is in the document, and the reader can
/// save it under that name or where the document came from.
#[test]
fn an_empty_file_of_a_crashed_save_as_loses_no_work_and_refuses_no_save() {
    for again in ["New.pdf", "Book.pdf"] {
        let (fixture, book) = drill("empty-new", "save-as-new", "move-reserved");
        let new = fixture.files.join("New.pdf");
        assert_eq!(fs::read(&new).unwrap(), b"");
        let mut doc = fixture.reopen();
        let edited = concat(&[ORIGINAL, EDIT_A]);
        assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
        assert!(doc.state().dirty && doc.snapshot().pending_publish.is_none());
        assert_eq!(current_bytes(&doc), edited);
        assert_eq!(doc.state().destination.unwrap(), resolved(&book));
        assert!(doc.take_kept_originals().is_empty());
        let saved = if again == "New.pdf" {
            // As the chooser approves a file that is there.
            let approved = witness::choice(&new).unwrap().unwrap();
            let state = doc.state();
            doc.save(SaveOptions {
                expected: state.current.map(|current| current.id),
                byte_revision: Some(state.byte_revision),
                save_as: Some(&new),
                save_as_expected: Expected::Version(approved),
                ..SaveOptions::default()
            })
            .unwrap()
        } else {
            save(&mut doc)
        };
        assert_saved(&saved);
        assert!(!doc.state().dirty);
        assert_eq!(fs::read(fixture.files.join(again)).unwrap(), edited);
        assert_eq!(
            fixture.beside(),
            [".0123456789abcdef.tmp", "Book.pdf", "New.pdf", "Other.pdf"]
        );
    }
}

/// What stands beside a copy under a made up name is of one that found it. Windows looked for it there.
#[test]
fn a_copy_under_a_made_up_name_recovers_nothing() {
    let fixture = Fixture::new("fresh-journal");
    let staged = fixture.file("staged", ORIGINAL);
    let copy = fixture.files.join("Book (0123456789abcdef).pdf");
    let journal = fixture.file(
        "Book (0123456789abcdef).pdf.evb-atomic-replace.json",
        b"of another",
    );
    replace::atomic_replace(&staged, &copy, replace::Target::Fresh, &mut || Ok(())).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), ORIGINAL);
    assert_eq!(fs::read(&journal).unwrap(), b"of another");
}

/// The empty file is replaced only while it is still that one, and a name that another writer has locked is not
/// taken. Where every name gets lost, the version stays where it is. The list of kept versions names no other file.
#[cfg(unix)]
#[test]
fn a_kept_original_takes_the_next_name_when_the_first_is_changed_or_locked() {
    for case in ["written", "replaced", "locked", "always"] {
        let fixture = Fixture::new(&format!("kept-next-{case}"));
        let state = fixture.base.join("profile-copy");
        super::name_locks::begin(&state);
        let list = fixture.base.join("list");
        fs::create_dir(&list).unwrap();
        kept_notices::begin(&list);
        let source = fixture.file("source", ORIGINAL);
        let book = fixture.files.join("Scan.pdf");
        let first = fixture.files.join("Scan (original).pdf");
        let second = fixture.files.join("Scan (original 2).pdf");
        refuse_moves(&["move-hard-link", "move-exclusive-rename"]);
        let _left = (case == "locked").then(|| super::name_locks::testing::left(&state, &first));
        let (files, target) = (fixture.files.clone(), first.clone());
        let is_done = std::cell::Cell::new(case == "locked");
        hooks::on("move-reserved", move || {
            match case {
                "always" => {
                    for name in fsio::list(&files)? {
                        if name != "source" {
                            fs::write(files.join(name), EXTERNAL)?;
                        }
                    }
                }
                _ if is_done.replace(true) => {}
                "written" => fs::write(&target, EXTERNAL)?,
                _ => {
                    // The old one stays open, so the new one cannot get its id.
                    let _old = fs::File::open(&target)?;
                    fs::remove_file(&target)?;
                    fs::write(&target, b"")?;
                }
            }
            Ok(())
        });
        let cause = Some(KeptCause::FailedSave);
        let kept = publication::keep_original_beside(&source, &book, cause);
        hooks::clear();
        if case == "always" {
            assert_eq!(kept.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&source).unwrap(), ORIGINAL);
            // No notice names a file of somebody else.
            assert_eq!(told(&list, &book), []);
            continue;
        }
        assert_eq!(kept.unwrap().kept, second, "{case}");
        assert_eq!(fs::read(&second).unwrap(), ORIGINAL, "{case}");
        assert_eq!(told(&list, &book), [(second, KeptCause::FailedSave)]);
        match case {
            "written" => assert_eq!(fs::read(&first).unwrap(), EXTERNAL),
            "replaced" => assert_eq!(fs::read(&first).unwrap(), b""),
            _ => assert!(!first.exists()),
        }
    }
}

/// The lock of a document is that of every name a Save makes beside it, whichever way it goes. A new kind of
/// helper that `place` does not know fails here.
#[test]
fn every_file_a_save_makes_beside_a_document_has_its_slot_or_a_random_name() {
    use super::place;
    use std::{cell::RefCell, rc::Rc};
    const POINTS: [&str; 9] = [
        "s3-copied",
        "s3-staged",
        "s4-checked",
        "s4-swap",
        "s4-exchanged",
        "s4-displaced",
        "s4-journal-displaced",
        "s4-replaced",
        "move-linked",
    ];
    let seen = Rc::new(RefCell::new(std::collections::BTreeSet::new()));
    for way in ["exchange", "displace", "journal"] {
        let fixture = Fixture::new(&format!("helpers-{way}"));
        let book = fixture.file("A book.pdf", ORIGINAL);
        let target = fixture.file("Its other name.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        for point in POINTS {
            let (seen, files) = (seen.clone(), fixture.files.clone());
            hooks::on(point, move || {
                seen.borrow_mut().extend(fsio::list(&files)?);
                Ok(())
            });
        }
        match way {
            "displace" => foreign::no_exchange(),
            "journal" => hooks::on("s4-in-place", || Err(io::Error::other(drill::Forced))),
            _ => {}
        }
        if way == "journal" {
            assert_saved(&save_as(&mut doc, &target).unwrap());
        } else {
            assert_saved(&save(&mut doc));
        }
        hooks::clear();
    }
    let slot = |name: &str| place::slots(&[Path::new(name)]);
    let documents = ["A book.pdf", "Its other name.pdf"].map(slot);
    assert_ne!(documents[0], documents[1]);
    let seen = seen.borrow();
    for name in seen.iter() {
        let slot = slot(name);
        assert!(slot.is_none() || documents.contains(&slot), "{name}");
    }
    for made in [".tmp", ".evb-replaced", ".evb-atomic-replace.json"] {
        assert!(
            seen.iter().any(|name| name.ends_with(made)),
            "{made}: {seen:?}"
        );
    }
    assert!(seen.iter().any(|name| name.contains(".bak-")), "{seen:?}");
}

/// 0.1.637 writes `rawPath` as the tab has it, and in `lookupPath` the folder as the disk spells it, without
/// `\\?\`. It folds the file name only where another file showed that the folder ignores case.
#[cfg(windows)]
#[test]
fn a_record_of_the_old_app_is_known_under_every_windows_spelling() {
    let swap = |text: &str| -> String {
        let swapped = text.chars().map(|c| {
            if c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        });
        swapped.collect()
    };
    for leaf in ["Neues Dokument.pdf", "neues dokument.pdf"] {
        let fixture = Fixture::new("windows-record");
        let folder = (fixture.files.join("Long Folder ".repeat(10).trim_end()))
            .join("Second Folder ".repeat(10).trim_end());
        fs::create_dir_all(&folder).unwrap();
        let verbatim = fs::canonicalize(&folder).unwrap();
        let folder = verbatim.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
        assert!(folder.len() > 260, "{folder}");
        let raw = format!(r"{}\Neues Dokument.pdf", swap(folder));
        let mut doc = new_document_of_the_old_app(&fixture, Path::new(&raw));
        drop(doc);
        let record = json!({
            "version": 1, "rawPath": raw, "lookupPath": format!(r"{folder}\{leaf}"),
            "realPath": null, "dev": null, "ino": null,
        });
        let path = fixture.store.root().join(signed::DIR).join("doc.json");
        fs::write(path, record.to_string()).unwrap();
        doc = fixture.reopen();
        let target = PathBuf::from(format!(r"{folder}\Neues Dokument.pdf"));
        let spellings = [
            target.clone(),
            PathBuf::from(&raw),
            PathBuf::from(raw.replace('\\', "/")),
            verbatim.join("NEUES DOKUMENT.PDF"),
        ];
        fs::write(&target, EXTERNAL).unwrap();
        for spelling in &spellings {
            let refused = save_as(&mut doc, spelling);
            assert!(
                matches!(refused, Err(StoreError::NameTaken)),
                "{}: {refused:?}",
                spelling.display()
            );
        }
        assert_eq!(fs::read(&target).unwrap(), EXTERNAL);
        fs::remove_file(&target).unwrap();
        assert_saved(&save_as(&mut doc, &spellings[1]).unwrap());
        append(&mut doc, EDIT_A);
        assert_saved(&save(&mut doc));
        assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    }
}

/// A document that was opened from its file has that file in its manifest. So its original stays protected
/// although the record was written while the drive was away.
#[test]
fn a_signed_original_stays_refused_while_its_drive_is_away_and_after() {
    let fixture = Fixture::new("signed-away");
    let drive = fixture.files.join("drive");
    let away = fixture.files.join("away");
    fs::create_dir(&drive).unwrap();
    let signed_pdf = drive.join("Signed.pdf");
    fs::write(&signed_pdf, ORIGINAL).unwrap();
    let mut doc = fixture.open_from(&signed_pdf);
    append(&mut doc, EDIT_A);
    drop(doc);
    fs::rename(&drive, &away).unwrap();
    record_without_a_file(&fixture, &signed_pdf);
    let refused = |doc: &mut DocumentDirectory, target: &Path| {
        assert_eq!(save(doc), SaveResult::NeedsSaveAs);
        let refused = save_as(doc, target);
        assert!(
            matches!(refused, Err(StoreError::SignedOriginal)),
            "{}: {refused:?}",
            target.display()
        );
    };
    refused(&mut fixture.reopen(), &signed_pdf);
    fs::rename(&away, &drive).unwrap();
    let mut doc = fixture.reopen();
    let mut spellings = vec![signed_pdf.clone(), drive.join(".").join("Signed.pdf")];
    let link = fixture.files.join("link");
    if make_link(&drive, &link) {
        spellings.push(link.join("Signed.pdf"));
    }
    let hard = fixture.files.join("Hard.pdf");
    if fs::hard_link(&signed_pdf, &hard).is_ok() {
        spellings.push(hard);
    }
    for target in &spellings {
        refused(&mut doc, target);
    }
    assert_eq!(fs::read(&signed_pdf).unwrap(), ORIGINAL);
}

/// A folder reached through a symbolic link saves where the link points, by Save and by Save As. A
/// destination that is itself a link is refused before anything is written, as in the old app.
#[test]
fn a_folder_reached_through_a_link_saves_where_it_points() {
    #[cfg(target_vendor = "apple")]
    {
        // The macOS system links the old app's rule admits, which every temp folder lies under.
        super::fsio::assert_no_symlink(Path::new("/var/folders/missing/Book.pdf")).unwrap();
        super::fsio::assert_no_symlink(Path::new("/tmp/missing/Book.pdf")).unwrap();
    }
    let fixture = Fixture::new("linked");
    let real = fixture.files.join("real");
    fs::create_dir_all(&real).unwrap();
    let linked = fixture.files.join("linked");
    if !make_link(&real, &linked) {
        eprintln!("this account cannot create symbolic links: skipped");
        return;
    }
    let book = real.join("Book.pdf");
    fs::write(&book, ORIGINAL).unwrap();
    let mut doc = fixture.open_from(&linked.join("Book.pdf"));
    assert_eq!(doc.state().destination, Some(resolved(&book)));
    append(&mut doc, EDIT_A);
    assert_saved(&save(&mut doc));
    assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    assert!(
        fs::symlink_metadata(&linked)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let copy = real.join("Copy.pdf");
    assert_saved(&save_as(&mut doc, &linked.join("Copy.pdf")).unwrap());
    assert_eq!(fs::read(&copy).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    assert_eq!(doc.state().destination, Some(resolved(&copy)));

    let other = Fixture::new("leaf-link");
    let target = other.file("Target.pdf", ORIGINAL);
    let leaf = other.files.join("Leaf.pdf");
    assert!(make_link(&target, &leaf));
    let mut doc = other.open_from(&leaf);
    append(&mut doc, EDIT_A);
    let state = doc.state();
    let refused = doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        ..SaveOptions::default()
    });
    assert!(
        matches!(&refused, Err(StoreError::Publication(failure)) if failure.external_write_committed == Some(false)),
        "{refused:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), ORIGINAL);
    assert!(
        fs::symlink_metadata(&leaf)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(doc.state().dirty);
    assert_eq!(other.beside(), ["Leaf.pdf", "Target.pdf"]);
}

/// Section 10.2, row 6: edit B lands after A published. Reopen shows A on disk and B dirty; the next Save
/// persists A+B once.
#[test]
fn a_later_edit_stays_dirty_and_saves_once() {
    let fixture = Fixture::new("frontier");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let state = doc.state();
    let result = doc
        .save(SaveOptions {
            expected: None,
            byte_revision: Some(state.byte_revision),
            commit: Some(Mutation::new(Change::Append(EDIT_A))),
            ..SaveOptions::default()
        })
        .unwrap();
    assert_saved(&result);
    append(&mut doc, EDIT_B);
    drop(doc);
    let mut doc = fixture.reopen();
    assert!(doc.state().dirty);
    assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    assert_saved(&save(&mut doc));
    assert_eq!(
        fs::read(&book).unwrap(),
        concat(&[ORIGINAL, EDIT_A, EDIT_B])
    );
    let fact = witness::path_fact(&book).unwrap();
    assert_saved(&save(&mut doc));
    assert_eq!(witness::path_fact(&book).unwrap(), fact, "saved once");
}

/// Section 10.2, row 8: while the destination's folder cannot be read, the unresolved record and the
/// local changes stay; after it comes back, recovery settles them.
#[cfg(unix)]
#[test]
fn an_unreadable_volume_keeps_the_record_until_it_returns() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new("volume");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    hooks::on("s4-replaced", || Err(io::Error::other(drill::Forced)));
    assert!(save_fails(&mut doc));
    hooks::clear();
    assert!(doc.snapshot().pending_publish.is_some());
    drop(doc);
    fs::set_permissions(&fixture.files, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&fixture.files).is_ok() {
        // Running as root: permissions do not hide the folder, so this host cannot stage the outage.
        fs::set_permissions(&fixture.files, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let doc = fixture.reopen();
    fs::set_permissions(&fixture.files, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(doc.snapshot().pending_publish.is_some(), "the record stays");
    assert!(doc.state().dirty);
    assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
    drop(doc);
    let doc = fixture.reopen();
    assert!(
        doc.snapshot().pending_publish.is_none(),
        "settled after the volume returned"
    );
    assert!(!doc.state().dirty);
    assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    assert_eq!(fixture.beside(), ["Book (original).pdf", "Book.pdf"]);
}

/// A Save fails after its bytes reached the file, so the reader is told it failed. The next start takes the
/// document for saved: the version replaced must have a name of its own by then, and the reader must know it.
#[test]
fn a_save_reported_as_failed_keeps_the_version_it_replaced() {
    for exchange in [true, false] {
        let fixture = Fixture::new("failed-save");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        if !exchange {
            foreign::no_exchange();
        }
        hooks::on("s4-replaced", || Err(io::Error::other(drill::Forced)));
        assert!(save_fails(&mut doc));
        hooks::clear();
        let told = doc.take_kept_originals();
        drop(doc);
        let doc = fixture.reopen();
        assert!(!doc.state().dirty, "exchange: {exchange}");
        doc.remove().unwrap();
        assert_eq!(
            fixture.beside(),
            ["Book (original).pdf", "Book.pdf"],
            "exchange: {exchange}"
        );
        assert_eq!(fs::read(&told[0].kept).unwrap(), ORIGINAL);
        assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    }
}

/// A Save As replaced another file and then failed. Neither a start nor a Save to the document's own file may take
/// the other file's old version with it.
#[test]
fn what_a_failed_save_as_replaced_is_never_removed() {
    for hidden in [false, true] {
        for crash in [false, true] {
            failed_save_as_then(hidden, crash);
        }
    }
}

/// `hidden`: the old version could not get a name of its own, and the store could not write anything down. All a
/// start then finds is the record made before the replacement, which is also all an earlier build leaves.
fn failed_save_as_then(hidden: bool, crash: bool) {
    let case = format!("hidden: {hidden}, crash: {crash}");
    let fixture = Fixture::new("failed-save-as");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let other = fixture.file("Other.pdf", EXTERNAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    if hidden {
        fail_and_leave_hidden();
    } else {
        hooks::on("s4-replaced", || Err(io::Error::other(drill::Forced)));
    }
    let state = doc.state();
    let failed = doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        save_as: Some(&other),
        save_as_expected: Expected::Version(witness::approval(&other).unwrap().unwrap()),
        ..SaveOptions::default()
    });
    hooks::clear();
    assert!(
        matches!(failed, Err(StoreError::Publication(_))),
        "{case}: {failed:?}"
    );
    let mut told = doc.take_kept_originals();
    assert_eq!(told.is_empty(), hidden, "{case}");
    if hidden {
        let record = doc.snapshot().pending_publish.clone().unwrap();
        assert!(record.extra.is_empty(), "{case}");
    }
    if crash {
        drop(doc);
        doc = fixture.reopen();
    } else {
        assert_saved(&save(&mut doc));
        assert_eq!(
            fs::read(&book).unwrap(),
            concat(&[ORIGINAL, EDIT_A]),
            "{case}"
        );
    }
    told.extend(doc.take_kept_originals());
    drop(doc);
    told.extend(fixture.reopen().take_kept_originals());
    assert_eq!(told.len(), 1, "{case}");
    assert_eq!(told[0].original, PathBuf::from(resolved(&other)), "{case}");
    assert_eq!(told[0].cause, KeptCause::FailedSave, "{case}");
    assert_eq!(fs::read(&told[0].kept).unwrap(), EXTERNAL, "{case}");
    assert_eq!(
        fs::read(&other).unwrap(),
        concat(&[ORIGINAL, EDIT_A]),
        "{case}"
    );
}

/// A Save fails and the replaced version cannot get a name of its own either: it stays at its hidden name, or at
/// the staging name an exchange left it under. Neither the next Save nor a start may take it for settled.
#[test]
fn a_version_a_failed_save_left_hidden_is_never_removed() {
    for (staged, crash) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("staged: {staged}, crash: {crash}");
        let fixture = Fixture::new("left-hidden");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        fail_and_leave_hidden();
        assert!(save_fails(&mut doc), "{case}");
        hooks::clear();
        assert!(doc.take_kept_originals().is_empty(), "{case}");
        if staged {
            let record = doc.snapshot().pending_publish.clone().unwrap();
            fs::rename(publication::displaced_path(&book), record.temp.unwrap()).unwrap();
        }
        let mut told = Vec::new();
        if !crash {
            append(&mut doc, EDIT_B);
            save(&mut doc);
            told.extend(doc.take_kept_originals());
        }
        drop(doc);
        let mut doc = fixture.reopen();
        told.extend(doc.take_kept_originals());
        assert!(!doc.state().dirty, "{case}");
        doc.remove().unwrap();
        assert_eq!(
            fixture.beside(),
            ["Book (original).pdf", "Book.pdf"],
            "{case}"
        );
        assert_eq!(told.len(), 1, "{case}");
        assert_eq!(told[0].cause, KeptCause::FailedSave, "{case}");
        assert_eq!(fs::read(&told[0].kept).unwrap(), ORIGINAL, "{case}");
    }
}

/// The next Save fails after it replaced the file, and from then on nothing can be moved and the store cannot write.
fn fail_and_leave_hidden() {
    hooks::on("s4-replaced", || {
        hooks::on("commit", || Err(io::Error::other(drill::Forced)));
        for step in [
            "move-write-through",
            "move-hard-link",
            "move-exclusive-rename",
            "move-plain-rename",
        ] {
            hooks::on(step, || Err(io::Error::other(drill::Forced)));
        }
        Err(io::Error::other(drill::Forced))
    });
}

/// The file system refused to give the replaced version a name of its own, so it still has its hidden one.
/// Another document opened from that same version saves: it knows those bytes, but they are not its to remove.
#[test]
fn a_save_never_removes_what_another_documents_failed_save_left() {
    let fixture = Fixture::new("two-documents");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut first = fixture.open_from(&book);
    let mut second = DocumentDirectory::create(
        &fixture.store,
        Name::File("Book.pdf"),
        Some("other".into()),
        Init::Destination(&book),
    )
    .unwrap();
    append(&mut first, EDIT_A);
    append(&mut second, EDIT_B);
    fail_and_leave_hidden();
    assert!(save_fails(&mut first));
    hooks::clear();
    assert!(first.take_kept_originals().is_empty());
    assert!(matches!(save(&mut second), SaveResult::Conflict { .. }));
    let told = second.take_kept_originals();
    assert_eq!(fs::read(&told[0].kept).unwrap(), ORIGINAL);
    assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
}

/// A loss of power can bring back the hidden old version after its record is gone. The reader has moved the
/// document since and saves to its old, free name.
#[test]
fn a_hidden_version_without_a_record_does_not_take_a_free_name() {
    let fixture = Fixture::new("hidden-without-record");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.files.join("Copy.pdf");
    fs::write(publication::displaced_path(&target), EXTERNAL).unwrap();
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    let state = doc.state();
    let saved = doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        save_as: Some(&target),
        save_as_expected: Expected::Missing,
        ..SaveOptions::default()
    });
    assert_saved(&saved.unwrap());
    assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    let told = doc.take_kept_originals();
    assert_eq!(told.len(), 1);
    assert_eq!(fs::read(&told[0].kept).unwrap(), EXTERNAL);
    assert_eq!(
        fixture.beside(),
        ["Book.pdf", "Copy (original).pdf", "Copy.pdf"]
    );
}

fn save_fails(doc: &mut DocumentDirectory) -> bool {
    let state = doc.state();
    doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        ..SaveOptions::default()
    })
    .is_err()
}

#[test]
fn a_revision_file_stays_while_a_reader_leases_it() {
    let fixture = Fixture::new("lease");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    doc.mutate(
        None,
        Mutation::new(Change::Rewrite {
            source: Source::Bytes(EXTERNAL),
            imported: false,
            open_only: false,
            destination: None,
        }),
    )
    .unwrap();
    let lease = doc.lease_current().unwrap();
    let leased = lease.path.clone();
    let expected = doc.state().current.map(|current| current.id);
    doc.mutate(
        expected,
        Mutation::new(Change::Rewrite {
            source: Source::Bytes(ORIGINAL),
            imported: false,
            open_only: false,
            destination: None,
        }),
    )
    .unwrap();
    doc.retain(&[]).unwrap();
    let name = leased.file_name().unwrap().to_string_lossy().into_owned();
    assert!(!doc.snapshot().named_files().contains(&name));
    assert_eq!(
        fs::read(&leased).unwrap(),
        EXTERNAL,
        "readable while leased"
    );
    drop(lease);
    assert!(!leased.exists(), "retired once released");
}

#[test]
fn the_store_refuses_a_live_profile() {
    let Some(live) = super::guard::live_roots(&super::guard::Environment::current())
        .into_iter()
        .next()
    else {
        return;
    };
    assert!(matches!(
        Store::open(&live.join("document-store")),
        Err(StoreError::LiveProfile(_))
    ));
}

#[test]
fn a_diagnostic_session_has_a_store_of_its_own_unless_one_is_named() {
    let root = |named| Store::diagnostic(named).unwrap().root().to_path_buf();
    let named_dir = tempfile::tempdir().unwrap();
    let named = named_dir.path().join("named-store");
    assert_eq!(root(Some(named.clone())), named);
    let own = root(None);
    assert!(own.starts_with(crate::jobs::root()), "{}", own.display());
    assert!(!own.starts_with(crate::application::profile_root().unwrap()));
    assert_eq!(root(None), own);
    // Its parent is held by this process, so no other app sweeps the store away.
    crate::jobs::scratch::sweep(&crate::jobs::root());
    assert!(own.parent().unwrap().is_dir());
    if std::env::var_os("EVB_NEXT_STORE_DIR").is_none() {
        let store = Store::for_session(None, None).unwrap().unwrap();
        assert_eq!(store.root(), own);
    }
}

// ---- The interruption table (section 10.2) with real process kills.

const SCENARIO_ENV: &str = "EVB_STORE_DRILL_SCENARIO";
const BASE_ENV: &str = "EVB_STORE_DRILL_BASE";
const CHILD_TEST: &str = "store::tests::drill_child";

/// What a drill child does on the copy until it reaches its point.
fn run_scenario(scenario: &str, fixture: &Fixture) {
    let mut doc = fixture.reopen();
    match scenario {
        "append" => {
            append(&mut doc, EDIT_B);
        }
        "rewrite" => {
            let expected = doc.state().current.map(|current| current.id);
            doc.mutate(
                expected,
                Mutation::new(Change::Rewrite {
                    source: Source::Bytes(EXTERNAL),
                    imported: false,
                    open_only: false,
                    destination: None,
                }),
            )
            .unwrap();
        }
        "save" => {
            save(&mut doc);
        }
        "save-sequence" => {
            hooks::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
            save(&mut doc);
        }
        "save-foreign" | "save-foreign-sequence" => {
            foreign::change_at("s4-checked", &fixture.files.join("Book.pdf"));
            if scenario == "save-foreign-sequence" {
                foreign::no_exchange();
            }
            save(&mut doc);
        }
        "save-as-foreign" | "save-as-approved" => {
            let target = fixture.files.join("Other.pdf");
            if scenario == "save-as-foreign" {
                foreign::change_at("s4-checked", &target);
            }
            let fact = witness::path_fact(&target).unwrap().unwrap();
            doc.save(SaveOptions {
                expected: doc.state().current.map(|current| current.id),
                save_as: Some(&target),
                save_as_expected: super::publication::Expected::Version(fact),
                ..SaveOptions::default()
            })
            .unwrap();
        }
        "save-as-new" => {
            refuse_moves(&[
                "move-write-through",
                "move-hard-link",
                "move-exclusive-rename",
            ]);
            doc.save(SaveOptions {
                expected: doc.state().current.map(|current| current.id),
                save_as: Some(&fixture.files.join("New.pdf")),
                save_as_expected: Expected::Missing,
                ..SaveOptions::default()
            })
            .unwrap();
        }
        "save-as-journaled" => {
            hooks::on("s4-in-place", || Err(io::Error::other(drill::Forced)));
            save_as(&mut doc, &fixture.files.join("Other.pdf")).unwrap();
        }
        other => panic!("unknown drill scenario {other}"),
    }
}

/// The child half: runs only when a drill started this binary for it.
#[test]
fn drill_child() {
    let (Ok(scenario), Ok(base)) = (std::env::var(SCENARIO_ENV), std::env::var(BASE_ENV)) else {
        return;
    };
    run_scenario(&scenario, &Fixture::at(PathBuf::from(base)));
    panic!("the drill finished without reaching its point");
}

/// Prepares a dirty document with edit A over the original, then kills a child at `point` of `scenario`.
fn drill(label: &str, scenario: &str, point: &str) -> (Fixture, PathBuf) {
    let fixture = Fixture::new(label);
    let book = fixture.file("Book.pdf", ORIGINAL);
    fixture.file("Other.pdf", EXTERNAL);
    // A file named like a staging copy that no record of this store names: never deleted.
    fixture.file(".0123456789abcdef.tmp", b"someone else's");
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    drop(doc);
    kill_at(&fixture, scenario, point);
    (fixture, book)
}

fn kill_at(fixture: &Fixture, scenario: &str, point: &str) {
    let marker = fixture.base.join("drill-marker");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([CHILD_TEST, "--exact", "--nocapture", "--test-threads=1"])
        .env(SCENARIO_ENV, scenario)
        .env(BASE_ENV, &fixture.base)
        .env(hooks::PAUSE_ENV, point)
        .env(hooks::MARKER_ENV, &marker)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while !marker.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut stderr).unwrap();
            panic!("the drill child exited ({status}) before {point}: {stderr}");
        }
        assert!(
            Instant::now() < deadline,
            "the drill child never reached {point}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = child.id();
    child.kill().unwrap();
    let status = child.wait().unwrap();
    eprintln!("drill {scenario}: killed child {pid} at {point} ({status})");
}

fn kept_beside(fixture: &Fixture) -> Vec<String> {
    fixture.beside()
}

/// Rows "before S2" and "while writing private output": the original is untouched, the prior revision
/// and its bytes are what reopens, and the partial bytes are not adopted.
#[test]
fn interrupted_edits_leave_the_original_and_the_prior_revision() {
    for (scenario, point) in [
        ("append", "s2-appended"),
        ("rewrite", "s2-revision-written"),
    ] {
        let (fixture, book) = drill("edit", scenario, point);
        let doc = fixture.reopen();
        assert_eq!(fs::read(&book).unwrap(), ORIGINAL, "{scenario}");
        assert_eq!(
            current_bytes(&doc),
            concat(&[ORIGINAL, EDIT_A]),
            "{scenario}"
        );
        assert!(doc.state().dirty);
        let current = doc.state().current.unwrap();
        assert_eq!(
            fs::metadata(doc.path(&current.file)).unwrap().len(),
            current.length,
            "{scenario}: the unfinished append is cut"
        );
        assert_eq!(store_files(&fixture), [current.file], "{scenario}");
    }
}

/// Rows "candidate validated, manifest not ready" and "after intent record, before replacement": the old
/// reference stays, only the recorded staging copy goes, the destination is not written, nothing retries.
#[test]
fn interrupted_staging_never_reaches_the_destination() {
    for point in ["s3-reserved", "s3-copied", "s3-staged", "s4-checked"] {
        let (fixture, book) = drill("stage", "save", point);
        let doc = fixture.reopen();
        assert_eq!(fs::read(&book).unwrap(), ORIGINAL, "{point}");
        assert!(doc.state().dirty, "{point}");
        assert!(doc.snapshot().pending_publish.is_none(), "{point}");
        assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
        assert_eq!(
            kept_beside(&fixture),
            [".0123456789abcdef.tmp", "Book.pdf", "Other.pdf"],
            "{point}"
        );
    }
}

/// Row "replacement done, acknowledgement lost": recovery finds the staged witness at the destination and
/// settles; a further Save does not publish again.
#[test]
fn a_lost_acknowledgement_is_settled_without_a_second_publish() {
    let mut points = vec![
        ("save", "s4-replaced"),
        ("save", "s5-set-aside"),
        ("save", "s5-before-acknowledge"),
        ("save-sequence", "s4-replaced"),
    ];
    if exchange_supported() {
        points.push(("save", "s4-exchanged"));
    }
    for (scenario, point) in points {
        let (fixture, book) = drill("ack", scenario, point);
        let mut doc = fixture.reopen();
        assert_eq!(
            fs::read(&book).unwrap(),
            concat(&[ORIGINAL, EDIT_A]),
            "{point}"
        );
        assert!(!doc.state().dirty, "{scenario} {point}");
        assert!(doc.snapshot().pending_publish.is_none());
        // Until the Save removed the version it replaced, nobody was told that it is done: that version stays.
        let told = doc.take_kept_originals();
        if point == "s5-before-acknowledge" {
            assert!(told.is_empty(), "{scenario} {point}");
            assert_eq!(
                kept_beside(&fixture),
                [".0123456789abcdef.tmp", "Book.pdf", "Other.pdf"],
                "{scenario} {point}"
            );
        } else {
            assert_eq!(told.len(), 1, "{scenario} {point}");
            assert_eq!(told[0].cause, KeptCause::FailedSave);
            assert_eq!(fs::read(&told[0].kept).unwrap(), ORIGINAL);
            assert_eq!(
                kept_beside(&fixture),
                [
                    ".0123456789abcdef.tmp",
                    "Book (original).pdf",
                    "Book.pdf",
                    "Other.pdf"
                ],
                "{scenario} {point}"
            );
        }
        let fact = witness::path_fact(&book).unwrap();
        assert_saved(&save(&mut doc));
        assert_eq!(
            witness::path_fact(&book).unwrap(),
            fact,
            "{point}: no second publish"
        );
    }
}

/// A computer that stops can leave the replaced file of a Save that was done, and no record names it. The next
/// Save cannot know what it is: it keeps it under a name the reader sees, and goes on.
#[test]
fn a_replaced_file_that_was_left_does_not_stop_the_next_save() {
    let fixture = Fixture::new("left-replaced");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let left = publication::displaced_path(&book);
    fs::write(&left, EXTERNAL).unwrap();
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    assert_saved(&save(&mut doc));
    assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    assert_eq!(fixture.beside(), ["Book (original).pdf", "Book.pdf"]);
    let kept = fixture.files.join("Book (original).pdf");
    assert_eq!(fs::read(kept).unwrap(), EXTERNAL);
    append(&mut doc, EDIT_A);
    assert_saved(&save(&mut doc));
    assert_eq!(fixture.beside(), ["Book (original).pdf", "Book.pdf"]);
}

/// The original moved aside and the copy not yet linked in: recovery puts the original back.
#[test]
fn a_displaced_original_is_restored() {
    let (fixture, book) = drill("displaced", "save-sequence", "s4-displaced");
    let doc = fixture.reopen();
    assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
    assert!(doc.state().dirty);
    assert_eq!(
        kept_beside(&fixture),
        [".0123456789abcdef.tmp", "Book.pdf", "Other.pdf"]
    );
}

/// Row "power loss with Windows replacement journal": a Save As over an existing file, killed after the
/// journaled fallback moved that file aside. Recovery restores it from the journal's backup before anything
/// treats the missing file as new.
#[test]
fn a_journaled_replacement_is_recovered_before_the_destination_is_trusted() {
    let (fixture, book) = drill("journal", "save-as-journaled", "s4-journal-displaced");
    let other = fixture.files.join("Other.pdf");
    assert!(!other.exists(), "the kill left the destination moved aside");
    assert!(replace::journal_path(&other).exists());
    let doc = fixture.reopen();
    assert_eq!(fs::read(&other).unwrap(), EXTERNAL);
    assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
    assert!(doc.state().dirty);
    assert_eq!(doc.state().destination, Some(resolved(&book)));
    assert_eq!(
        kept_beside(&fixture),
        [".0123456789abcdef.tmp", "Book.pdf", "Other.pdf"]
    );
}

/// A manifest replacement cut short leaves the previous manifest, and its temp file goes on open.
#[test]
fn an_interrupted_manifest_write_keeps_the_previous_manifest() {
    let (fixture, book) = drill("manifest", "append", "manifest-temp-written");
    let doc = fixture.reopen();
    assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
    assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
    assert_eq!(store_files(&fixture), [doc.state().current.unwrap().file]);
}

fn exchange_supported() -> bool {
    if cfg!(windows) {
        return false;
    }
    let dir = testing::scratch("exchange");
    let (left, right) = (dir.join("left"), dir.join("right"));
    fs::write(&left, b"l").unwrap();
    fs::write(&right, b"r").unwrap();
    let supported =
        replace::exchange(&left, &right, &|| Ok(())).unwrap() == replace::Exchange::Swapped;
    fs::remove_dir_all(&dir).unwrap();
    supported
}

/// The new bytes are in place, so the Save is done, and it names no copy, as there is none.
#[cfg(unix)]
#[test]
fn a_save_whose_swap_lost_the_replaced_file_is_done() {
    let fixture = Fixture::new("lost-by-swap");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    hooks::swap_renames_over(&book);
    let result = save(&mut doc);
    hooks::clear();
    let SaveResult::Saved { kept_original, .. } = result else {
        panic!("the Save was refused: {result:?}");
    };
    assert_eq!(kept_original, None);
    assert!(!doc.state().dirty);
    assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
}

/// macOS 15 answers a swap on FAT32 with success, but renames over the file and loses it.
#[cfg(target_os = "macos")]
#[test]
fn a_replacement_on_a_fat_volume_keeps_the_replaced_file() {
    let folder = testing::scratch("fat-volume");
    let (image, volume) = (folder.join("fat.dmg"), folder.join("volume"));
    fs::create_dir(&volume).unwrap();
    let mounted = testing::MountedDiskImage::create_and_attach(&image, &volume, "FAT32");

    let (temp, book) = (volume.join("staged.tmp"), volume.join("Book.pdf"));
    let backup = volume.join("backup.tmp");
    fs::write(&temp, b"new").unwrap();
    fs::write(&book, b"old").unwrap();
    let target = replace::Target::BackUp(&backup, &|| Ok(()));
    let replaced = replace::atomic_replace(&temp, &book, target, &mut || Ok(()));
    let found = (fs::read(&book), fs::read(&backup), temp.exists());

    mounted.detach();
    fs::remove_dir_all(&folder).unwrap();
    replaced.unwrap();
    assert_eq!(found.0.unwrap(), b"new");
    assert_eq!(found.1.unwrap(), b"old");
    assert!(!found.2);
}

/// OneDrive marks each folder it syncs with a reparse point that leads nowhere else. Those tags are its own,
/// so this folder carries another harmless one. A junction does lead elsewhere and stays refused.
#[cfg(windows)]
#[test]
fn a_synced_folder_is_not_a_link() {
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
        System::IO::DeviceIoControl,
    };
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    let mark = |folder: &Path, reparse: &[u8]| {
        fs::create_dir(folder).unwrap();
        let folder = fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(folder)
            .unwrap();
        let mut returned = 0;
        let marked = unsafe {
            DeviceIoControl(
                folder.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                reparse.as_ptr().cast(),
                reparse.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(marked, 0, "{}", std::io::Error::last_os_error());
    };
    let fixture = Fixture::new("synced");

    // REPARSE_GUID_DATA_BUFFER: a tag, the data's length, two reserved bytes, a GUID and the data. Bit 28
    // lets a folder that is a reparse point hold files, as OneDrive's do.
    let synced = fixture.files.join("synced");
    let mut reparse = 0x1000_0055_u32.to_le_bytes().to_vec();
    reparse.extend([4, 0, 0, 0]);
    reparse.extend([0x5A; 16]);
    reparse.extend([0; 4]);
    mark(&synced, &reparse);
    super::fsio::assert_no_symlink(&synced.join("Book.pdf")).unwrap();

    // REPARSE_DATA_BUFFER of a junction: offsets and lengths of the target and of the name to show.
    let junction = fixture.files.join("junction");
    let target: Vec<u8> = std::ffi::OsString::from(format!(r"\??\{}", fixture.base.display()))
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    let length = target.len() as u16;
    let mut reparse = 0xA000_0003_u32.to_le_bytes().to_vec();
    for field in [length + 12, 0, 0, length, length + 2, 0] {
        reparse.extend(field.to_le_bytes());
    }
    reparse.extend(target);
    reparse.extend([0; 4]);
    mark(&junction, &reparse);
    let refused = super::fsio::assert_no_symlink(&junction.join("Book.pdf")).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
}

// ---- NTFS sharing (D25): another process holds the file open without delete sharing.

#[cfg(windows)]
const HOLD_ENV: &str = "EVB_STORE_HOLD_FILE";
#[cfg(windows)]
const HOLD_SHARE_ENV: &str = "EVB_STORE_HOLD_SHARE";
#[cfg(windows)]
const HOLD_MARKER_ENV: &str = "EVB_STORE_HOLD_MARKER";

/// The child half: holds a file open, sharing reads (and writes with `read-write`) but never deletion, as a
/// reader such as a PDF viewer does, until it is killed.
#[cfg(windows)]
#[test]
fn hold_child() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let (Ok(path), Ok(share), Ok(marker)) = (
        std::env::var(HOLD_ENV),
        std::env::var(HOLD_SHARE_ENV),
        std::env::var(HOLD_MARKER_ENV),
    ) else {
        return;
    };
    let share = match share.as_str() {
        "read" => FILE_SHARE_READ,
        _ => FILE_SHARE_READ | FILE_SHARE_WRITE,
    };
    let _held = fs::OpenOptions::new()
        .read(true)
        .share_mode(share)
        .open(path)
        .unwrap();
    fs::write(marker, b"held").unwrap();
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[cfg(windows)]
fn hold(base: &Path, path: &Path, share: &str) -> std::process::Child {
    let marker = base.join(format!(
        "held-{}",
        path.file_name().unwrap().to_string_lossy()
    ));
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "store::tests::hold_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HOLD_ENV, path)
        .env(HOLD_SHARE_ENV, share)
        .env(HOLD_MARKER_ENV, &marker)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while !marker.exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "the holder exited before holding {}",
            path.display()
        );
        assert!(
            Instant::now() < deadline,
            "the holder never held {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}

/// Save and Save As over a file another process holds open without delete sharing fail as in the old app:
/// the replacement (and the journaled fallback) cannot move the file, the original keeps its bytes, and no
/// staging copy, backup or journal stays beside it. Once the holder lets go, the next Save settles the
/// records and publishes.
#[cfg(windows)]
#[test]
fn a_file_held_without_delete_sharing_is_never_replaced() {
    for share in ["read", "read-write"] {
        let fixture = Fixture::new("held");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let other = fixture.file("Other.pdf", EXTERNAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let holders = [
            hold(&fixture.base, &book, share),
            hold(&fixture.base, &other, share),
        ];
        let state = doc.state();
        let saved = doc.save(SaveOptions {
            expected: state.current.as_ref().map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        assert!(
            matches!(saved, Err(StoreError::Publication(_))),
            "{share}: {saved:?}"
        );
        let state = doc.state();
        let saved_as = doc.save(SaveOptions {
            expected: state.current.as_ref().map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            save_as: Some(&other),
            ..SaveOptions::default()
        });
        assert!(
            matches!(saved_as, Err(StoreError::Publication(_))),
            "{share}: {saved_as:?}"
        );
        assert_eq!(fs::read(&book).unwrap(), ORIGINAL, "{share}");
        assert_eq!(fs::read(&other).unwrap(), EXTERNAL, "{share}");
        assert_eq!(fixture.beside(), ["Book.pdf", "Other.pdf"], "{share}");
        assert!(doc.state().dirty, "{share}");
        for mut holder in holders {
            holder.kill().unwrap();
            holder.wait().unwrap();
        }
        assert_saved(&save(&mut doc));
        assert_eq!(
            fs::read(&book).unwrap(),
            concat(&[ORIGINAL, EDIT_A]),
            "{share}"
        );
        assert_eq!(fs::read(&other).unwrap(), EXTERNAL, "{share}");
        assert_eq!(fixture.beside(), ["Book.pdf", "Other.pdf"], "{share}");
        assert!(!doc.state().dirty, "{share}");
    }
}

/// A scanner opens the new staging file without delete sharing and outlasts the retries. On a volume with hard
/// links the new file takes the name and only its staging name cannot go; without them the promotion itself
/// fails. Either way the Save fails, and after Discard the original can be read while the file is still held.
#[cfg(windows)]
#[test]
fn a_held_staging_file_never_costs_the_original() {
    use std::{cell::RefCell, rc::Rc};
    for hard_links in [true, false] {
        let fixture = Fixture::new("held-staging");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let holder = Rc::new(RefCell::new(None));
        let (base, files, held) = (fixture.base.clone(), fixture.files.clone(), holder.clone());
        hooks::on("s3-staged", move || {
            let staged = fs::read_dir(&files)?
                .map(|entry| entry.unwrap())
                .find(|entry| replace::is_sibling_temp_name(&entry.file_name().to_string_lossy()))
                .unwrap();
            *held.borrow_mut() = Some(hold(&base, &staged.path(), "read-write"));
            Ok(())
        });
        if !hard_links {
            // What `CreateHardLinkW` answers on exFAT; the exclusive rename after it is the real one.
            hooks::on("move-hard-link", || Err(io::Error::from_raw_os_error(1)));
        }
        let state = doc.state();
        let saved = doc.save(SaveOptions {
            expected: state.current.as_ref().map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        hooks::clear();
        assert!(
            matches!(saved, Err(StoreError::Publication(_))),
            "hard links: {hard_links}, {saved:?}"
        );
        let (kept, at_book) = if hard_links {
            ("Book (original).pdf", concat(&[ORIGINAL, EDIT_A]))
        } else {
            ("Book.pdf", ORIGINAL.to_vec())
        };
        assert_eq!(
            fs::read(&book).unwrap(),
            at_book,
            "hard links: {hard_links}"
        );
        // The staging file cannot go yet, so the record stays for the next start.
        assert!(doc.remove().is_err(), "hard links: {hard_links}");
        assert_eq!(fs::read(fixture.files.join(kept)).unwrap(), ORIGINAL);
        assert_eq!(
            fs::read(&book).unwrap(),
            at_book,
            "hard links: {hard_links}"
        );
        let mut holder = holder.borrow_mut().take().unwrap();
        holder.kill().unwrap();
        holder.wait().unwrap();
        fixture.reopen().remove().unwrap();
        let expected: &[&str] = if hard_links {
            &["Book (original).pdf", "Book.pdf"]
        } else {
            &["Book.pdf"]
        };
        assert_eq!(fixture.beside(), expected);
        assert_eq!(fs::read(fixture.files.join(kept)).unwrap(), ORIGINAL);
    }
}

/// An unplugged drive answers "not found" for the original and for its hidden name alike. That is no proof
/// that nothing was moved aside: Discard keeps the record, and the next start puts the original back.
#[test]
fn a_volume_that_is_away_keeps_the_record_through_a_discard() {
    let fixture = Fixture::new("away");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    hooks::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
    refuse_moves(&[
        "move-write-through",
        "move-hard-link",
        "move-exclusive-rename",
        "move-plain-rename",
    ]);
    let state = doc.state();
    assert!(
        doc.save(SaveOptions {
            expected: state.current.as_ref().map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        })
        .is_err()
    );
    hooks::clear();
    assert!(!book.exists());
    let away = fixture.files.with_file_name("away");
    fs::rename(&fixture.files, &away).unwrap();
    assert!(doc.remove().is_err());
    fs::rename(&away, &fixture.files).unwrap();
    let doc = fixture.reopen();
    assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
    doc.remove().unwrap();
    assert_eq!(fixture.beside(), ["Book.pdf"]);
}

// ---- Copies for the old reader (D14): `desktop/scripts/old-reader-check.mjs` opens them with the
// TypeScript store and the Electron publication.

const COPIES_ENV: &str = "EVB_STORE_COPIES_OUT";
const RETURNED_ENV: &str = "EVB_STORE_COPIES_RETURNED";

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    witness::hex(&Sha256::digest(bytes))
}

fn expectation(case: &str, fixture: &Fixture, doc: &DocumentDirectory) -> Value {
    let state = doc.state();
    let original_now = ["Renamed.pdf", "Signed.pdf"]
        .map(|name| fixture.files.join(name))
        .into_iter()
        .find(|path| path.exists());
    json!({
        "case": case,
        "base": fixture.base,
        "storeRoot": fixture.store.root(),
        "id": doc.id(),
        "currentId": state.current.as_ref().map(|current| current.id),
        "currentSha256": state.current.as_ref().map(|_| sha256(&current_bytes(doc))),
        "destination": state.destination,
        "dirty": state.dirty,
        "drafts": doc.drafts().unwrap(),
        "historyIds": state.history.iter().map(|revision| revision.id()).collect::<Vec<_>>(),
        "pendingPublish": doc.snapshot().pending_publish.is_some(),
        "protectedOriginal": state.protected_original.as_ref().map(|protected| &protected.raw_path),
        "originalNow": original_now,
    })
}

/// Writes native copies for the old reader when `EVB_STORE_COPIES_OUT` names a folder.
#[test]
fn writes_copies_for_the_old_reader() {
    let Ok(out) = std::env::var(COPIES_ENV) else {
        return;
    };
    let out = PathBuf::from(out);
    let mut cases = Vec::new();
    let mut case = |name: &str, build: &dyn Fn(&Fixture) -> DocumentDirectory| {
        let base = out.join(name);
        fs::create_dir_all(&base).unwrap();
        let fixture = Fixture::at(base);
        let doc = build(&fixture);
        cases.push(expectation(name, &fixture, &doc));
    };
    case("saved", &|fixture| {
        let mut doc = fixture.open_from(&fixture.file("Book.pdf", ORIGINAL));
        append(&mut doc, EDIT_A);
        assert_saved(&save(&mut doc));
        doc
    });
    case("dirty-append", &|fixture| {
        let mut doc = fixture.open_from(&fixture.file("Book.pdf", ORIGINAL));
        append(&mut doc, EDIT_A);
        doc.retain(&[1]).unwrap();
        append(&mut doc, EDIT_B);
        doc
    });
    case("drafts", &|fixture| {
        let mut doc = fixture.open_from(&fixture.file("Book.pdf", ORIGINAL));
        doc.set_drafts(
            None,
            Some(json!({"notes": ["kept"]})),
            DraftGuard::default(),
        )
        .unwrap();
        doc
    });
    case("unacknowledged-publish", &|fixture| {
        let mut doc = fixture.open_from(&fixture.file("Book.pdf", ORIGINAL));
        append(&mut doc, EDIT_A);
        hooks::on("s5-before-acknowledge", || {
            Err(io::Error::other(drill::Forced))
        });
        let state = doc.state();
        let saved = doc.save(SaveOptions {
            expected: state.current.map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        hooks::clear();
        assert!(matches!(
            saved,
            Ok(SaveResult::Saved {
                acknowledgment_error: Some(_),
                ..
            })
        ));
        assert!(doc.snapshot().pending_publish.is_some());
        doc
    });
    // A scan cleanup result of the old app: after the takeover only Save As can write it.
    case("left-destination", &|fixture| {
        let mut doc = fixture.open_from(&fixture.file("Book-clean.pdf", ORIGINAL));
        let drafts = Some(json!({"notes": ["kept"]}));
        doc.set_drafts(None, drafts, DraftGuard::default()).unwrap();
        doc.leave_destination().unwrap();
        assert!(doc.state().dirty && doc.state().destination.is_none());
        doc
    });
    case("signed-original", &|fixture| {
        let signed_pdf = fixture.file("Signed.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&signed_pdf);
        doc.protect_signed_original(&signed_pdf).unwrap();
        append(&mut doc, EDIT_A);
        doc
    });
    case("repaired-original-renamed", &|fixture| {
        let damaged = fixture.file("Damaged.pdf", ORIGINAL);
        let mut doc = DocumentDirectory::create(
            &fixture.store,
            Name::File("Damaged.pdf"),
            Some("doc".into()),
            Init::Prepared(&damaged, manifest::PreparedOpen::Repaired),
        )
        .unwrap();
        append(&mut doc, EDIT_A);
        drop(doc);
        // As a version without the record of completeness left it, and the person renamed the file.
        let path = fixture.doc_dir().join(manifest::MANIFEST_NAME);
        let mut stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        stored.as_object_mut().unwrap().remove("evbPagesComplete");
        fs::write(&path, stored.to_string()).unwrap();
        fs::rename(&damaged, fixture.files.join("Renamed.pdf")).unwrap();
        fixture.reopen()
    });
    fs::write(
        out.join("expect.json"),
        serde_json::to_vec_pretty(&cases).unwrap(),
    )
    .unwrap();
}

/// Opens what the old reader saved back, when `EVB_STORE_COPIES_RETURNED` names its report.
#[test]
fn reads_copies_the_old_reader_saved() {
    let Ok(report) = std::env::var(RETURNED_ENV) else {
        return;
    };
    let report: Vec<Value> = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    assert!(!report.is_empty());
    for entry in report {
        let store = Store::open(Path::new(entry["storeRoot"].as_str().unwrap())).unwrap();
        let doc = DocumentDirectory::open(&store, entry["id"].as_str().unwrap()).unwrap();
        let state = doc.state();
        assert_eq!(state.dirty, entry["dirty"].as_bool().unwrap(), "{entry}");
        assert_eq!(
            state.current.as_ref().map(|current| current.id),
            entry["currentId"].as_u64(),
            "{entry}"
        );
        if let Some(digest) = entry["currentSha256"].as_str() {
            assert_eq!(sha256(&current_bytes(&doc)), digest, "{entry}");
        }
        if let Some(destination) = entry["destination"].as_str() {
            assert_eq!(state.destination.as_deref(), Some(destination), "{entry}");
            if let Some(digest) = entry["destinationSha256"].as_str() {
                assert_eq!(sha256(&fs::read(destination).unwrap()), digest, "{entry}");
            }
        }
    }
}

/// ED-24: settling an interrupted publish whose displaced original was modified by another program
/// exposes the destination and the kept path on `DocumentDirectory::take_kept_originals()`.
#[test]
fn interrupted_publish_recovery_returns_kept_original_path() {
    let fixture = Fixture::new("ed24-interrupted-publish");
    let pdf = fixture.file("book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&pdf);
    append(&mut doc, EDIT_A);
    // Simulate a crash after the publish moved an externally modified file to `.evb-replaced`
    // and recorded `pending_publish` in the manifest.
    let displaced = super::publication::displaced_path(&pdf);
    fs::write(&displaced, b"%PDF-1.4 externally modified before crash\n").unwrap();
    let manifest_path = fixture.doc_dir().join(super::manifest::MANIFEST_NAME);
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["pendingPublish"] = serde_json::json!({
        "destination": resolved(&pdf),
        "witness": "size:999",
    });
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    drop(doc);

    let mut reopened = fixture.reopen();
    let kept = reopened.take_kept_originals();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].original, PathBuf::from(resolved(&pdf)));
    assert!(
        kept[0].kept.exists(),
        "kept original file must exist at {:?}",
        kept[0].kept
    );
    assert_eq!(
        fs::read(&kept[0].kept).unwrap(),
        b"%PDF-1.4 externally modified before crash\n"
    );
}

/// Save, Save As and the settling of an interrupted publish under the longest names the volume takes.
#[test]
fn long_names_are_saved_and_an_interrupted_save_finds_its_backup() {
    // The last length whose backup fits beside it, the first that does not, and the longest.
    for length in [241, 242, 255] {
        let name = format!("{}.pdf", "a".repeat(length - 4));
        let fixture = Fixture::new("long-names");
        let pdf = fixture.file(&name, ORIGINAL);
        let displaced = super::publication::displaced_path(&pdf);
        if length == 241 {
            assert_eq!(
                displaced.file_name().unwrap().to_string_lossy(),
                format!(".{name}.evb-replaced")
            );
        }
        let mut doc = fixture.open_from(&pdf);
        append(&mut doc, EDIT_A);
        assert_saved(&save(&mut doc));
        assert_eq!(fs::read(&pdf).unwrap(), concat(&[ORIGINAL, EDIT_A]));
        assert_eq!(fixture.beside(), [name.as_str()]);

        // A crash moved another program's version aside and left the publish pending.
        fs::write(&displaced, EXTERNAL).unwrap();
        let path = fixture.doc_dir().join(manifest::MANIFEST_NAME);
        let mut stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        stored["pendingPublish"] = json!({ "destination": resolved(&pdf), "witness": "size:999" });
        fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
        drop(doc);
        let mut doc = fixture.reopen();
        let kept = doc.take_kept_originals();
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read(&kept[0].kept).unwrap(), EXTERNAL);
        assert!(!displaced.exists());

        let target = fixture
            .files
            .join(format!("{}.pdf", "b".repeat(length - 4)));
        assert_saved(&save_as(&mut doc, &target).unwrap());
        assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    }
}

/// A volume that takes names of 143 bytes, as an encrypted home folder: what a Save has to keep gets a
/// name that fits, and the next Save works.
#[test]
fn a_kept_original_gets_a_name_a_volume_with_short_names_takes() {
    for name in [
        format!("{}.pdf", "a".repeat(139)),
        format!("{}.pdf", "я".repeat(69)),
    ] {
        let fixture = Fixture::new("short-names");
        let pdf = fixture.file(&name, ORIGINAL);
        let mut doc = fixture.open_from(&pdf);
        append(&mut doc, EDIT_A);
        hooks::names_up_to(143);
        for (copy, end) in [" (original).pdf", " (original 2).pdf"]
            .into_iter()
            .enumerate()
        {
            // An interrupted Save left another program's version aside.
            let displaced = super::publication::displaced_path(&pdf);
            fs::write(&displaced, EXTERNAL).unwrap();
            let saved = save(&mut doc);
            assert!(matches!(saved, SaveResult::Saved { .. }), "{saved:?}");
            assert!(!displaced.exists());
            let kept: Vec<String> = fixture
                .beside()
                .into_iter()
                .filter(|beside| beside.ends_with(end))
                .collect();
            assert_eq!(kept.len(), 1, "{:?}", fixture.beside());
            assert!(kept[0].len() <= 143);
            assert_eq!(fs::read(fixture.files.join(&kept[0])).unwrap(), EXTERNAL);
            assert_eq!(fixture.beside().len(), copy + 2);
            append(&mut doc, EDIT_B);
        }
        hooks::clear();
    }
}

/// A private copy is revision 1 with the baseline's witness: nothing to publish, no new byte revision,
/// and stored edits stay valid. A touched destination moves the witness with the baseline.
#[test]
fn a_private_copy_is_the_unchanged_first_revision() {
    let fixture = Fixture::new("private-copy");
    let source = fixture.file("open.pdf", b"opened");
    let mut document = fixture.open_from(&source);
    document
        .set_drafts(None, Some(json!({"note": 1})), DraftGuard::default())
        .unwrap();
    let revision = document.state().byte_revision;
    let copy = document.copy_path();
    fs::write(&copy, b"opened").unwrap();
    document.adopt_copy(&copy).unwrap();
    assert!(!copy.exists());
    let state = document.state();
    assert_eq!(state.byte_revision, revision);
    assert_eq!(state.current.as_ref().map(|current| current.id), Some(1));
    assert!(!document.snapshot().needs_publication());
    let lease = document.baseline_copy().unwrap();
    assert_eq!(fs::read(&lease.path).unwrap(), b"opened");
    // There is never a second one.
    document.clone_destination(|_| true).unwrap();
    assert_eq!(document.state().current, state.current);
    document.rebaseline("file-v2:6:1:2:3".into()).unwrap();
    assert!(!document.snapshot().needs_publication());
    assert!(document.baseline_copy().is_some());
    assert!(matches!(
        document
            .set_drafts(None, None, DraftGuard::default())
            .unwrap(),
        DraftResult::Stored(_)
    ));
    assert!(document.snapshot().has_no_user_edits());
}

/// A file locked in Finder is cloned with its lock. The copy must still go with the document.
#[cfg(target_os = "macos")]
#[test]
fn the_copy_of_a_locked_file_can_be_removed() {
    let fixture = Fixture::new("locked-copy");
    let source = fixture.file("open.pdf", b"opened");
    let lock = |flags: &str| {
        assert!(
            std::process::Command::new("chflags")
                .arg(flags)
                .arg(&source)
                .status()
                .unwrap()
                .success()
        );
    };
    lock("uchg,uappnd,hidden");
    let mut document = fixture.open_from(&source);
    document.clone_destination(|_| true).unwrap();
    let copy = document.baseline_copy().unwrap();
    let flags = std::os::macos::fs::MetadataExt::st_flags(&fs::metadata(&copy.path).unwrap());
    assert_eq!(flags, libc::UF_HIDDEN, "only what blocks writing goes");
    drop(copy);
    let removed = document.remove();
    lock("nouchg,nouappnd,nohidden");
    removed.unwrap();
}

#[test]
fn cr2_drafts_roundtrip_sixty_four_levels() {
    let fixture = Fixture::new("cr2-depth-drafts");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let mut items = Vec::new();
    for level in (0..64).rev() {
        items = vec![json!({"title":format!("Level {level}"),"pageIndex":0,"items":items})];
    }
    let drafts = json!({"metadata":{"bookmarks":{"revision":1,"dirty":true,"items":items}}});
    assert_eq!(
        doc.set_drafts(None, Some(drafts.clone()), DraftGuard::default())
            .unwrap(),
        DraftResult::Stored(None)
    );
    drop(doc);
    assert_eq!(fixture.reopen().drafts().unwrap(), Some(drafts));
}

#[cfg(unix)]
#[test]
fn a_share_without_a_full_sync_takes_a_save_and_a_disk_error_stops_it() {
    let fixture = Fixture::new("full-sync");
    let path = fixture.file("book.pdf", ORIGINAL);
    let copy = fixture.files.join("copy.pdf");
    let mut doc = fixture.open_from(&path);
    append(&mut doc, EDIT_A);

    hooks::full_sync_answers(hooks::EIO);
    let state = doc.state();
    let failed = doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        ..SaveOptions::default()
    });
    assert!(
        !matches!(failed, Ok(SaveResult::Saved { .. })),
        "{failed:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), ORIGINAL);
    hooks::clear();
    drop(doc);

    let mut doc = fixture.reopen();
    hooks::full_sync_answers(hooks::EIO);
    let failed = save_as(&mut doc, &copy);
    assert!(
        !matches!(failed, Ok(SaveResult::Saved { .. })),
        "{failed:?}"
    );
    assert!(!copy.exists());
    hooks::clear();
    drop(doc);

    let mut doc = fixture.reopen();
    hooks::full_sync_answers(hooks::ENOTSUP);
    assert_saved(&save(&mut doc));
    assert_eq!(fs::read(&path).unwrap(), concat(&[ORIGINAL, EDIT_A]));
    append(&mut doc, EDIT_B);
    assert_saved(&save_as(&mut doc, &copy).unwrap());
    assert_eq!(
        fs::read(&copy).unwrap(),
        concat(&[ORIGINAL, EDIT_A, EDIT_B])
    );
    hooks::clear();
}

/// Puts `bytes` into the file at `path` and its modification time back, as a backup does.
fn put_back(path: &Path, bytes: &[u8]) {
    let written = fs::metadata(path).unwrap().modified().unwrap();
    // A volume's clock moves in steps.
    std::thread::sleep(Duration::from_millis(50));
    fs::write(path, bytes).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(written).unwrap();
}

/// How often the first bytes of a file were read for their content since the last call.
fn whole_reads() -> impl Fn() -> u32 {
    let count = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = count.clone();
    hooks::on("whole-read", move || {
        seen.set(seen.get() + 1);
        Ok(())
    });
    move || count.take()
}

#[test]
fn unsaved_work_counts_in_the_file_this_process_wrote_without_reading_it() {
    let fixture = Fixture::new("held-identity");
    let source = fixture.file("output.pdf", ORIGINAL);
    let doc = DocumentDirectory::generated(&fixture.store, "New.pdf", Some("doc".into()), &source)
        .unwrap();
    let file = doc.path(&doc.state().current.unwrap().file);
    let reads = whole_reads();
    assert!(doc.holds_unsaved_work());
    drop(doc);
    let doc = fixture.reopen();
    assert!(doc.holds_unsaved_work());
    assert_eq!(reads(), 0, "a file nobody changed is not read");

    put_back(&file, &vec![b' '; ORIGINAL.len()]);
    assert!(!doc.holds_unsaved_work());
    hooks::clear();
}

/// A document with drafts on a private copy whose content the store noted.
fn imported(fixture: &Fixture) -> DocumentDirectory {
    let mut doc = DocumentDirectory::create(
        &fixture.store,
        Name::Ext("pdf"),
        Some("doc".into()),
        Init::Source {
            source: Source::Bytes(ORIGINAL),
            imported: true,
            open_only: false,
            destination: None,
        },
    )
    .unwrap();
    doc.set_drafts(Some(1), Some(json!({"note": 1})), DraftGuard::default())
        .unwrap();
    doc
}

#[test]
fn a_retry_lease_cannot_authorize_replaced_working_bytes() {
    let fixture = Fixture::new("retry-working");
    let doc = imported(&fixture);
    let lease = doc.lease_current().unwrap();
    // The proof borrows nothing of the directory, so a slow read never holds up a Save.
    let proof = doc.lease_proof(&lease).unwrap();
    assert!(proof.holds().unwrap());
    put_back(&lease.path, &vec![b' '; ORIGINAL.len()]);
    assert!(!proof.holds().unwrap());
    assert!(doc.lease_proof(&lease).unwrap() == proof);
}

#[test]
fn a_touched_file_with_unsaved_work_proves_itself_by_its_noted_content() {
    let fixture = Fixture::new("held-content");
    let doc = imported(&fixture);
    let file = doc.path(&doc.state().current.unwrap().file);
    let reads = whole_reads();
    assert!(doc.holds_unsaved_work());
    assert_eq!(reads(), 0);
    put_back(&file, ORIGINAL);
    assert!(doc.holds_unsaved_work());
    assert_eq!(reads(), 2, "only two undisturbed reads prove it");
    put_back(&file, &vec![b' '; ORIGINAL.len()]);
    assert!(!doc.holds_unsaved_work());
    hooks::clear();
}

/// The next start opens the name, not the file that was read.
#[test]
fn unsaved_work_does_not_count_when_another_file_takes_its_name_during_the_check() {
    for (point, touched) in [("change-time", false), ("whole-read", true)] {
        let fixture = Fixture::new(&format!("held-replaced-{point}"));
        let doc = imported(&fixture);
        let file = doc.path(&doc.state().current.unwrap().file);
        if touched {
            put_back(&file, ORIGINAL);
        }
        let other = fixture.file("other.pdf", &vec![b' '; ORIGINAL.len()]);
        let (from, to) = (other.clone(), file.clone());
        hooks::on(point, move || {
            if from.exists() {
                fs::rename(&from, &to)?;
            }
            Ok(())
        });
        assert!(!doc.holds_unsaved_work(), "{point}");
        assert!(!other.exists(), "{point}: nothing was replaced");
        hooks::clear();
    }
}

#[test]
fn unsaved_work_in_a_file_that_does_not_open_does_not_count() {
    let fixture = Fixture::new("held-unreadable");
    let source = fixture.file("output.pdf", ORIGINAL);
    let doc = DocumentDirectory::generated(&fixture.store, "New.pdf", Some("doc".into()), &source)
        .unwrap();
    let file = doc.path(&doc.state().current.unwrap().file);
    assert!(doc.holds_unsaved_work());
    std::thread::sleep(Duration::from_millis(50));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, PermissionsExt::from_mode(0o0)).unwrap();
    }
    #[cfg(windows)]
    let _alone = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap()
    };
    assert!(!doc.holds_unsaved_work());
}

/// Without a private copy the drafts lie on the person's own file. Its size and time decide only while
/// nothing is known of its bytes.
#[test]
fn unsaved_work_on_the_persons_file_counts_only_while_its_known_bytes_are_there() {
    let fixture = Fixture::new("held-own-file");
    let path = fixture.file("a.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&path);
    let stored = doc.set_drafts(None, Some(json!({"note": 1})), DraftGuard::default());
    assert!(
        matches!(stored, Ok(DraftResult::Stored(None))),
        "there is no private copy"
    );
    assert!(doc.holds_unsaved_work());
    let content = witness::content_of_path(&path, ORIGINAL.len() as u64).unwrap();
    doc.describe_opened(&content, None, None).unwrap();
    assert!(doc.holds_unsaved_work());

    let fact = witness::path_fact(&path).unwrap();
    put_back(&path, &vec![b' '; ORIGINAL.len()]);
    assert_eq!(witness::path_fact(&path).unwrap(), fact);
    assert!(!doc.holds_unsaved_work());

    // A program that only touched the file changed nothing the drafts need.
    fs::write(&path, ORIGINAL).unwrap();
    assert_ne!(witness::path_fact(&path).unwrap(), fact);
    assert!(doc.holds_unsaved_work());
}

/// An undo makes an older file current again, but does not approve what another program put into it.
#[test]
fn an_undo_does_not_approve_a_changed_file() {
    let fixture = Fixture::new("held-undo");
    let source = fixture.file("output.pdf", ORIGINAL);
    let mut doc =
        DocumentDirectory::generated(&fixture.store, "New.pdf", Some("doc".into()), &source)
            .unwrap();
    doc.retain(&[1]).unwrap();
    let first = doc.path(&doc.state().current.unwrap().file);
    let rewrite = Change::Rewrite {
        source: Source::Bytes(EXTERNAL),
        imported: false,
        open_only: false,
        destination: None,
    };
    let committed = doc.mutate(Some(1), Mutation::new(rewrite)).unwrap();
    assert!(matches!(committed, MutationResult::Committed(_)));
    put_back(&first, &vec![b' '; ORIGINAL.len()]);
    assert!(doc.holds_unsaved_work(), "only the current file counts");
    let restored = doc.restore(Some(2), 1, DraftsAfter::Keep, None).unwrap();
    assert!(matches!(restored, RestoreResult::Committed(_)));
    assert!(!doc.holds_unsaved_work());
}

/// A thread that hangs in a dead drive keeps the files of its process open after the exit, and shares the
/// ownership so that nothing drops it. A child that holds both files stands for it here.
#[cfg(unix)]
#[test]
fn the_next_start_has_the_store_although_work_hangs_past_the_exit() {
    const CHILD: &str = "EVB_TEST_EXIT_WITH_HANGING_WORK";
    let claim = crate::application::Instance::claim_for_test;
    if let Some(profile) = std::env::var_os(CHILD).map(PathBuf::from) {
        let owned = super::Ownership {
            store: Some(super::installed::lock::StoreLock::new(&profile).unwrap()),
            instance: claim(&profile).unwrap().unwrap(),
            activation: None,
            unrecorded: Default::default(),
        };
        owned.store.as_ref().unwrap().share_for_test();
        owned.instance.share_lock_for_test();
        let hanging = (Command::new("sleep").arg("120"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        fs::write(profile.join("hanging"), hanging.id().to_string()).unwrap();
        std::mem::forget(owned.until_exit());
        std::process::exit(0);
    }
    let profile = testing::scratch("exit-with-hanging-work");
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store::tests::the_next_start_has_the_store_although_work_hangs_past_the_exit",
        ])
        .env(CHILD, &profile)
        .status()
        .unwrap();
    assert!(status.success());
    let next = claim(&profile);
    let store = super::installed::lock::StoreLock::new(&profile);
    let hanging = fs::read_to_string(profile.join("hanging")).unwrap();
    // SAFETY: the test started this process, and nothing has waited for it yet that could free its number.
    assert_eq!(
        unsafe { libc::kill(hanging.parse().unwrap(), libc::SIGKILL) },
        0
    );
    assert!(next.unwrap().is_some());
    store.unwrap();
    fs::remove_dir_all(profile).unwrap();
}

/// An update starts the app again at once, while the threads of the old process still run. A child stands for
/// that process: its Save waits in the drive, or it is about to cut a copy, it gives the store back, and its
/// thread goes on only after the next owner has opened the document.
#[cfg(unix)]
#[test]
fn a_save_that_outlives_the_release_changes_nothing_of_the_next_owner() {
    const CHILD: &str = "EVB_TEST_SAVE_AFTER_RELEASE";
    const CUT: &str = "copy-before-cut";
    let wait_for = |file: &Path| {
        let since = Instant::now();
        while !file.exists() {
            assert!(since.elapsed() < Duration::from_secs(60), "{file:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let parts = |base: &Path| (base.join("profile-copy"), base.join("files/book.pdf"));
    if let Some(base) = std::env::var_os(CHILD).map(PathBuf::from) {
        let fixture = Fixture::at(base.clone());
        let (profile, book) = parts(&base);
        fs::create_dir_all(&profile).unwrap();
        let owned = super::Ownership {
            store: Some(super::installed::lock::StoreLock::new(&profile).unwrap()),
            instance: crate::application::Instance::claim_for_test(&profile)
                .unwrap()
                .unwrap(),
            activation: None,
            unrecorded: Default::default(),
        };
        let _owned = owned.until_exit();
        fs::write(&book, ORIGINAL).unwrap();
        let mut doc = DocumentDirectory::create(
            &fixture.store,
            Name::File("book.pdf"),
            None,
            Init::Destination(&book),
        )
        .unwrap();
        doc.mutate(None, Mutation::new(Change::Append(EDIT_A)))
            .unwrap();
        let (waits, waiting) = std::sync::mpsc::channel();
        let point = fs::read_to_string(base.join("point")).unwrap();
        let is_cut = point == CUT;
        if is_cut {
            // Undo, with a redo that names more of the same file.
            let first = doc.state().current.unwrap().id;
            let second = append(&mut doc, EDIT_B).id;
            doc.retain(&[first, second]).unwrap();
            doc.restore(Some(second), first, DraftsAfter::Clear, None)
                .unwrap();
            assert!(doc.state().history.iter().any(|kept| kept.id() == second));
        }
        let opened = base.join("opened");
        let late = std::thread::spawn(move || {
            hooks::on(&point, move || {
                waits.send(()).unwrap();
                wait_for(&opened);
                Ok(())
            });
            let state = doc.state();
            if is_cut {
                assert!(doc.own_current_file().is_err());
            } else {
                let _ = doc.save(SaveOptions {
                    expected: state.current.map(|current| current.id),
                    byte_revision: Some(state.byte_revision),
                    ..SaveOptions::default()
                });
            }
            let next = doc.state().current.map(|current| current.id);
            assert!(
                doc.mutate(next, Mutation::new(Change::Append(EDIT_B)))
                    .is_err()
            );
            assert!(doc.clean_up().is_err());
        });
        waiting.recv().unwrap();
        super::release_owned();
        fs::write(base.join("released"), b"").unwrap();
        late.join().unwrap();
        let kept = KeptOriginal::new(&book, base.join("kept.pdf"), KeptCause::FailedSave);
        assert!(super::kept_notices::note(&profile, &kept).is_err());
        return;
    }
    fn files(dir: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else {
                let bytes = fs::read(&path).unwrap();
                found.push((path, bytes));
            }
        }
        found.sort();
    }
    for (point, is_installed) in [
        ("s4-checked", false),
        ("s5-before-acknowledge", true),
        (CUT, false),
    ] {
        let base = testing::scratch(&format!("save-after-release-{point}"));
        fs::write(base.join("point"), point).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "store::tests::a_save_that_outlives_the_release_changes_nothing_of_the_next_owner",
            ])
            .env(CHILD, &base)
            .spawn()
            .unwrap();
        wait_for(&base.join("released"));
        let (profile, book) = parts(&base);
        let next = crate::application::Instance::claim_for_test(&profile);
        assert!(next.unwrap().is_some(), "{point}");
        super::installed::lock::StoreLock::new(&profile).unwrap();
        let store = Fixture::at(base.clone()).store.clone();
        let id = store.document_ids().unwrap().pop().unwrap();
        let mut doc = DocumentDirectory::open(&store, &id).unwrap();
        let edited = [ORIGINAL, EDIT_A].concat();
        assert_eq!(current_bytes(&doc), edited, "{point}");
        if point == CUT {
            // The name of the copy that the old process is about to cut, for more bytes than it leaves.
            let copy = format!("r{}.pdf", doc.snapshot().next);
            let bytes = EDIT_B.repeat(3);
            append(&mut doc, &bytes);
            assert_eq!(doc.snapshot().current.as_ref().unwrap().file, copy);
        }
        let now = || {
            let mut found = Vec::new();
            files(store.root(), &mut found);
            files(book.parent().unwrap(), &mut found);
            found
        };
        let before = now();
        fs::write(base.join("opened"), b"").unwrap();
        assert!(child.wait().unwrap().success(), "{point}");
        assert!(now() == before, "{point}");
        let saved = if is_installed { &edited[..] } else { ORIGINAL };
        assert_eq!(fs::read(&book).unwrap(), saved, "{point}");
        drop(doc);
        fs::remove_dir_all(base).unwrap();
    }
}

/// A copy of unsaved changes gets its name while the app ends. The disk is slow, so the exit cannot wait for it:
/// it gives nothing away, and the copy that is not in place yet never comes. One that begins after the exit
/// makes not even its folder.
#[cfg(unix)]
#[test]
fn a_copy_of_unsaved_changes_never_outlives_the_release() {
    use super::installed::left_out;
    const CHILD: &str = "EVB_TEST_COPY_AFTER_RELEASE";
    const DRAFTS: &str = "drafts-1.json";
    if let Some(base) = std::env::var_os(CHILD).map(PathBuf::from) {
        let profile = base.join("profile-copy");
        let owned = super::Ownership {
            store: Some(super::installed::lock::StoreLock::new(&profile).unwrap()),
            instance: crate::application::Instance::claim_for_test(&profile)
                .unwrap()
                .unwrap(),
            activation: None,
            unrecorded: Default::default(),
        };
        let _owned = owned.until_exit();
        let drafts = base.join(DRAFTS);
        let (waits, waiting) = std::sync::mpsc::channel();
        let (store, late_drafts, opened) =
            (base.join("store"), drafts.clone(), base.join("opened"));
        let late = std::thread::spawn(move || {
            hooks::on("move-hard-link", move || {
                waits.send(()).unwrap();
                wait_for(&opened);
                Ok(())
            });
            assert!(left_out::keep_changes(&store, "book", DRAFTS, &late_drafts).is_err());
            assert_eq!(fsio::list(&store.join("left-out")).unwrap(), [""; 0]);
        });
        waiting.recv().unwrap();
        super::release_owned();
        fs::write(base.join("released"), b"").unwrap();
        late.join().unwrap();
        let other = base.join("other-store");
        assert!(left_out::keep_changes(&other, "book", DRAFTS, &drafts).is_err());
        assert_eq!(fsio::list(&other).unwrap(), [""; 0]);
        return;
    }
    let base = testing::scratch("copy-after-release");
    for folder in ["profile-copy", "store", "other-store"] {
        fs::create_dir(base.join(folder)).unwrap();
    }
    fs::write(base.join(DRAFTS), b"unsaved text").unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store::tests::a_copy_of_unsaved_changes_never_outlives_the_release",
        ])
        .env(CHILD, &base)
        .spawn()
        .unwrap();
    wait_for(&base.join("released"));
    let next = super::installed::lock::StoreLock::new(&base.join("profile-copy"));
    fs::write(base.join("opened"), b"").unwrap();
    assert!(child.wait().unwrap().success());
    assert!(next.is_err(), "the store is given away under a change");
    super::installed::lock::StoreLock::new(&base.join("profile-copy")).unwrap();
    fs::remove_dir_all(base).unwrap();
}

/// Waits for a file that the other process of a test writes.
#[cfg(unix)]
fn wait_for(file: &Path) {
    let since = Instant::now();
    while !file.exists() {
        assert!(since.elapsed() < Duration::from_secs(60), "{file:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
const LATE_STEP: &str = "EVB_TEST_LATE_STEP";

/// The old process of the tests below. It gives the store away while the system has the call after the
/// point `step` of its Save, which happens only once the file `opened` is there.
#[cfg(unix)]
#[test]
fn late_step_child() {
    let Some(base) = std::env::var_os(LATE_STEP).map(PathBuf::from) else {
        return;
    };
    let fixture = Fixture::at(base.clone());
    let profile = base.join("profile-copy");
    fs::create_dir_all(&profile).unwrap();
    let owned = super::Ownership {
        store: Some(super::installed::lock::StoreLock::new(&profile).unwrap()),
        instance: crate::application::Instance::claim_for_test(&profile)
            .unwrap()
            .unwrap(),
        activation: None,
        unrecorded: Default::default(),
    };
    let _owned = owned.until_exit();
    let step = fs::read_to_string(base.join("step")).unwrap();
    let mut doc = fixture.open_from(&fixture.file("Book.pdf", ORIGINAL));
    append(&mut doc, EDIT_A);
    let (waits, waiting) = std::sync::mpsc::channel();
    let late = std::thread::spawn(move || {
        super::name_locks::begin(&profile);
        if step != "s4-swap" {
            hooks::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
        }
        hooks::on(&step, move || {
            waits.send(()).unwrap();
            wait_for(&base.join("opened"));
            Ok(())
        });
        assert!(save_fails(&mut doc));
    });
    waiting.recv().unwrap();
    super::release_owned();
    fs::write(fixture.base.join("released"), b"").unwrap();
    late.join().unwrap();
}

/// Starts the process above and takes the store after it.
#[cfg(unix)]
fn after_a_late_step(label: &str, step: &str) -> (Fixture, std::process::Child) {
    after_a_late_step_in(Fixture::new(label), step)
}

/// Waits until the process has done all of its exit but the last call.
#[cfg(unix)]
fn after_a_late_step_in(fixture: Fixture, step: &str) -> (Fixture, std::process::Child) {
    fs::write(fixture.base.join("step"), step).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "store::tests::late_step_child"])
        .env(LATE_STEP, &fixture.base)
        .spawn()
        .unwrap();
    wait_for(&fixture.base.join("released"));
    let profile = fixture.base.join("profile-copy");
    let next = crate::application::Instance::claim_for_test(&profile);
    assert!(next.unwrap().is_some());
    super::installed::lock::StoreLock::new(&profile).unwrap();
    (fixture, child)
}

/// The old process is past its last question and the system has its call, but the drive has not done it yet.
/// Nobody can take that back. So the next owner leaves the file and the record of the Save alone until it is
/// done, and then settles the Save as it went.
#[cfg(unix)]
#[test]
fn a_step_still_under_way_after_the_release_keeps_its_record_and_its_file() {
    use super::{lease, name_locks};
    let ways = ["s4-displace", "s4-swap"]
        .into_iter()
        .flat_map(|step| [(step, false), (step, true)]);
    for (step, tries_to_save) in ways {
        if step == "s4-swap" && !exchange_supported() {
            continue;
        }
        let (fixture, mut child) =
            after_a_late_step(&format!("under-way-{step}-{tries_to_save}"), step);
        let profile = fixture.base.join("profile-copy");
        name_locks::begin(&profile);
        let book = fixture.files.join("Book.pdf");
        let edited = concat(&[ORIGINAL, EDIT_A]);

        let beside = fixture.beside();
        let mut doc = fixture.reopen();
        assert_eq!(current_bytes(&doc), edited);
        assert!(doc.snapshot().pending_publish.is_some());
        assert!(lease::is_left_locked(&book));
        assert!(!lease::is_left_locked(&fixture.files.join("Other.pdf")));
        // The Save can still change what it named after the file, and nobody can tell whose a random name is.
        for helper in [
            publication::displaced_path(&book),
            replace::journal_path(&book),
            replace::sibling_temp(&book),
        ] {
            assert!(lease::is_left_locked(&helper), "{helper:?}");
        }
        if tries_to_save {
            assert!(save_fails(&mut doc));
        }
        assert_eq!(fixture.beside(), beside);
        assert!(doc.take_kept_originals().is_empty());
        drop(doc);

        fs::write(fixture.base.join("opened"), b"").unwrap();
        assert!(child.wait().unwrap().success());
        assert!(!lease::is_left_locked(&book));
        let mut doc = fixture.reopen();
        assert!(doc.snapshot().pending_publish.is_none());
        assert_eq!(current_bytes(&doc), edited);
        let told = doc.take_kept_originals();
        if step == "s4-swap" {
            assert_eq!(fs::read(&book).unwrap(), edited);
            assert_eq!(told.len(), 1);
            assert_eq!(fs::read(&told[0].kept).unwrap(), ORIGINAL);
        } else {
            // It was moved aside and nothing took its place, so it is back.
            assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
            assert!(told.is_empty());
        }
        if !tries_to_save {
            assert_eq!(doc.state().dirty, step != "s4-swap");
            append(&mut doc, EDIT_B);
            assert_saved(&save(&mut doc));
            let saved = concat(&[ORIGINAL, EDIT_A, EDIT_B]);
            assert_eq!(fs::read(&book).unwrap(), saved);
        }
    }
}

/// The first one can hang, and nobody has given it up: the reader looks at the other one.
#[test]
fn a_second_step_on_a_file_is_refused_when_the_first_does_not_end() {
    use super::{lease, reach::drills};
    let fixture = Fixture::new("second-step");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let first = lease::lock_destination(&book).unwrap();
    let (done, second) = std::sync::mpsc::channel();
    let asked = book.clone();
    std::thread::spawn(move || {
        // Only for its short limit.
        let _drive = drills::Dead::new(&asked.with_file_name("Elsewhere.pdf"));
        let refused = lease::lock_destination(&asked).err();
        let _ = done.send(refused.map(|error| error.kind()));
    });
    let refused = second.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(refused, Some(io::ErrorKind::TimedOut));
    drop(first);
    lease::lock_destination(&book).unwrap();
}

/// Another step in this app and a Save of another one wait for a slow copy as long as it gets on: here 64 KiB each
/// 150 ms, so a whole MiB takes longer than either waits for a silent drive.
#[test]
fn a_second_step_waits_for_a_copy_that_gets_on() {
    use super::{lease, name_locks, place, reach::drills};
    let fixture = Fixture::new("slow-copy");
    let book = fixture.file("Book.pdf", &vec![b'x'; 2 << 20]);
    let state = fixture.base.join("locks");
    fs::create_dir(&state).unwrap();
    name_locks::begin(&state);
    let first = lease::lock_destination(&book).unwrap();
    let (done, others) = std::sync::mpsc::channel();
    let (asked, locks, here) = (book.clone(), state.clone(), done.clone());
    std::thread::spawn(move || {
        name_locks::begin(&locks);
        // Only for its short limit.
        let _drive = drills::Dead::new(&asked.with_file_name("Elsewhere.pdf"));
        let refused = lease::lock_destination(&asked).err();
        let _ = here.send(("here", refused.map(|error| error.kind())));
    });
    let asked = book.clone();
    std::thread::spawn(move || {
        name_locks::begin(&state);
        // Only the lock files, as another process has them.
        let slots = place::slots(&[&asked]);
        let refused = name_locks::take(slots.as_ref(), Duration::from_secs(2)).err();
        let _ = done.send(("elsewhere", refused.map(|error| error.kind())));
    });
    fsio::NO_CLONE.set(true);
    hooks::on("piece-copied", || {
        // chance-ok: this is the slow drive
        std::thread::sleep(Duration::from_millis(150));
        Ok(())
    });
    fsio::copy_new(&book, &fixture.files.join("Copy.pdf")).unwrap();
    hooks::clear();
    fsio::NO_CLONE.set(false);
    drop(first);
    for _ in 0..2 {
        let (who, refused) = others.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(refused, None, "{who}");
    }
    let copy = fs::read(fixture.files.join("Copy.pdf")).unwrap();
    assert_eq!(copy, fs::read(&book).unwrap());
}

/// The system can tell only once that written bytes are lost. The last flush then succeeds, and the copy is not good.
#[test]
fn a_failed_flush_within_a_copy_is_never_a_good_save() {
    let fixture = Fixture::new("lost-writeback");
    let original = vec![b'x'; 9 << 20];
    let book = fixture.file("Book.pdf", &original);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    let pieces = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let copies = pieces.clone();
    fsio::NO_CLONE.set(true);
    hooks::on("piece-copied", move || {
        copies.set(copies.get() + 1);
        Ok(())
    });
    let seen = pieces.clone();
    let failed = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let failed_at = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let counts = failed.clone();
    let recorded_at = failed_at.clone();
    hooks::on("full-sync", move || {
        if seen.get() > 0 && counts.get() == 0 {
            counts.set(1);
            recorded_at.set(seen.get());
            return Err(io::Error::other("bytes lost"));
        }
        Ok(())
    });
    assert!(save_fails(&mut doc));
    hooks::clear();
    fsio::NO_CLONE.set(false);
    assert_eq!(failed.get(), 1);
    assert_eq!(failed_at.get(), (8 << 20) / (64 << 10));
    assert!(pieces.get() < (9 << 20) / (64 << 10));
    assert!(doc.state().dirty);
    assert_eq!(fs::read(&book).unwrap(), original);
    assert_eq!(fixture.beside(), ["Book.pdf"]);
    assert_saved(&save(&mut doc));
}

/// The record of a replacement is a file. A folder that takes its name belongs to somebody else.
#[test]
fn the_end_of_a_replacement_removes_no_folder() {
    let fixture = Fixture::new("journal-folder");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.file("Other.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    hooks::on("s4-in-place", || Err(io::Error::other(drill::Forced)));
    let files = fixture.files.clone();
    let kept = std::rc::Rc::new(std::cell::RefCell::new(PathBuf::new()));
    let made = kept.clone();
    hooks::on("s4-journal-displaced", move || {
        let names = fsio::list(&files)?;
        let journal = names
            .iter()
            .find(|name| name.ends_with(".evb-atomic-replace.json"));
        let folder = files.join(journal.unwrap());
        fs::remove_file(&folder)?;
        fs::create_dir(&folder)?;
        *made.borrow_mut() = folder.join("mine.txt");
        fs::write(folder.join("mine.txt"), b"mine")
    });
    let _ = save_as(&mut doc, &target);
    hooks::clear();
    assert_eq!(fs::read(&*kept.borrow()).unwrap(), b"mine");
}

/// A document of another profile, with an edit of its own.
#[cfg(unix)]
fn elsewhere(store: &Store, id: &str, file: &Path) -> DocumentDirectory {
    let name = file.file_name().unwrap().to_string_lossy();
    let init = Init::Destination(file);
    let mut doc =
        DocumentDirectory::create(store, Name::File(&name), Some(id.into()), init).unwrap();
    append(&mut doc, EDIT_B);
    doc
}

fn save_a_copy_of(doc: &mut DocumentDirectory, base: &Path) -> Result<SaveResult, StoreError> {
    let state = doc.state();
    doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        save_as: Some(base),
        save_as_expected: Expected::Fresh(None),
        ..SaveOptions::default()
    })
}

fn save_a_copy(doc: &mut DocumentDirectory, base: &Path) -> Result<PathBuf, StoreError> {
    let saved = save_a_copy_of(doc, base)?;
    assert_saved(&saved);
    Ok(doc.state().destination.unwrap().into())
}

/// The process above has ended for its user, and the last step of its Save on Book.pdf still waits in the drive. It
/// holds the lock of that name, or of every name where those of the names cannot be used. Another profile then
/// writes no name that can be the same, whichever way it takes its own lock, and nothing of either is lost.
#[cfg(unix)]
#[test]
fn two_profiles_never_write_one_name_whichever_locks_they_can_use() {
    use super::name_locks::{self, COMMON, FOLDER};
    use std::os::unix::fs::PermissionsExt as _;
    for has_all in [false, true] {
        let fixture = Fixture::new(&format!("two-profiles-{has_all}"));
        let state = fixture.base.join("profile-copy");
        let table = state.join(FOLDER);
        fs::create_dir_all(&state).unwrap();
        if has_all {
            fs::write(&table, b"in the way").unwrap();
        }
        let (fixture, mut child) = after_a_late_step_in(fixture, "s4-displace");
        name_locks::begin(&state);
        let second = Store::open(&fixture.base.join("second")).unwrap();
        let twin = fixture.base.join("twin");
        fs::create_dir(&twin).unwrap();
        // The same file, the same name under what could be another mount, and another name.
        let files = [
            fixture.files.join("Book.pdf"),
            twin.join("BOOK.pdf"),
            fixture.file("Other.pdf", ORIGINAL),
        ];
        fs::write(&files[1], ORIGINAL).unwrap();
        let mut docs = ["book", "twin", "other"]
            .iter()
            .zip(&files)
            .map(|(id, file)| elsewhere(&second, id, file))
            .collect::<Vec<_>>();
        let beside = fixture.beside();
        let is_refused = |doc: &mut DocumentDirectory, file: &Path, at: &str| {
            assert!(save_fails(doc), "{at}");
            assert!(doc.state().dirty, "{at}");
            assert_eq!(fs::read(file).unwrap(), ORIGINAL, "{at}");
            assert_eq!(fixture.beside(), beside, "{at}");
        };

        if has_all {
            fs::remove_file(&table).unwrap();
        }
        for (doc, file) in docs.iter_mut().zip(&files).take(2) {
            is_refused(doc, file, "by its name");
        }
        if has_all {
            is_refused(&mut docs[2], &files[2], "all names are taken");
        }
        // The other order: this one needs all names.
        if table.exists() {
            fs::rename(&table, state.join("away")).unwrap();
        }
        fs::write(&table, b"in the way").unwrap();
        for (doc, file) in docs.iter_mut().zip(&files) {
            is_refused(doc, file, "by all names");
        }
        // No lock at all can be used. Only a name that nobody can know is written.
        let common = state.join(COMMON);
        fs::set_permissions(&common, fs::Permissions::from_mode(0o0)).unwrap();
        let is_unusable = fs::File::open(&common).is_err();
        if is_unusable {
            is_refused(&mut docs[2], &files[2], "without a lock");
            let refused = super::lease::lock_destination(&files[2]).err().unwrap();
            assert_eq!(name_locks::unknown(&refused), Some(&*state));
        }
        let mut copied = elsewhere(&second, "copied", &files[0]);
        let copy = save_a_copy(&mut copied, &twin.join("Book.pdf")).unwrap();
        let edited = concat(&[ORIGINAL, EDIT_B]);
        assert_eq!(fs::read(&copy).unwrap(), edited);
        // It is a known name from now on.
        append(&mut copied, EDIT_A);
        assert!(save_fails(&mut copied));
        assert_eq!(fs::read(&copy).unwrap(), edited);
        fs::set_permissions(&common, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(&table).unwrap();
        // With the lock there and all names taken it works too.
        let next = save_a_copy(&mut copied, &twin.join("Book.pdf")).unwrap();
        assert_ne!(next, copy);
        assert_eq!(fs::read(&next).unwrap(), concat(&[&edited, EDIT_A]));
        assert_eq!(fs::read(&files[1]).unwrap(), ORIGINAL);
        assert_eq!(fixture.beside(), beside);

        // The file and the record of the first are as they were, and its Save ends as it would have alone.
        fs::write(fixture.base.join("opened"), b"").unwrap();
        assert!(child.wait().unwrap().success());
        let mut first = fixture.reopen();
        assert!(first.snapshot().pending_publish.is_none());
        assert_eq!(current_bytes(&first), concat(&[ORIGINAL, EDIT_A]));
        assert!(first.state().dirty && first.take_kept_originals().is_empty());
        for (doc, file) in docs.iter_mut().zip(&files) {
            assert_saved(&save(doc));
            assert_eq!(fs::read(file).unwrap(), edited);
        }
    }
}

/// A fixture whose Saves put what they keep on a list, and the profile of that list.
fn listing(label: &str) -> (Fixture, PathBuf) {
    let fixture = Fixture::new(label);
    let profile = fixture.base.join("profile-copy");
    fs::create_dir_all(&profile).unwrap();
    kept_notices::begin(&profile);
    (fixture, profile)
}

/// A Save that finds the version of another program and keeps it.
fn save_notice_beside_a_change(doc: &mut DocumentDirectory, book: &Path) -> KeptOriginal {
    append(doc, EDIT_A);
    foreign::change_at("s4-checked", book);
    let SaveResult::Saved {
        kept_original: Some(kept),
        acknowledgment_error: None,
        ..
    } = save(doc)
    else {
        panic!("the Save kept nothing");
    };
    kept
}

fn save_beside_a_change(doc: &mut DocumentDirectory, book: &Path) -> PathBuf {
    save_notice_beside_a_change(doc, book).kept
}

fn told(profile: &Path, book: &Path) -> Vec<(PathBuf, KeptCause)> {
    let found = kept_notices::find(profile, book);
    found.into_iter().map(|it| (it.kept, it.cause)).collect()
}

/// The app can end right after the file got its name. A start tells of it all the same.
#[test]
fn a_kept_version_is_on_the_list_before_it_gets_its_name() {
    let (fixture, profile) = listing("listed-first");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let notice = save_notice_beside_a_change(&mut doc, &book);
    let kept = notice.kept.clone();
    hooks::clear();
    // Nobody has written it down since.
    assert_eq!(
        told(&profile, &book),
        [(kept.clone(), KeptCause::OtherProgram)]
    );

    kept_notices::forget(&profile, &notice).unwrap();
    // What the window writes after the Save.
    let window = || {
        let noted = kept_notices::note(&profile, &notice).unwrap();
        kept_notices::remember_noted(&profile, &notice, &noted).unwrap();
    };
    window();
    assert_eq!(told(&profile, &book), [], "dismissed");
    // The reader has removed the copy, and the next one gets its name.
    fs::remove_file(&kept).unwrap();
    assert_eq!(save_beside_a_change(&mut doc, &book), kept);
    hooks::clear();
    window();
    window();
    assert_eq!(
        told(&profile, &book),
        [(kept.clone(), KeptCause::OtherProgram)]
    );
}

/// The app ends when the list has the name and the file has not. Nothing but the record of the Save moves it.
#[test]
fn a_listed_version_that_is_still_hidden_is_told_where_it_is() {
    for name_is_taken in [false, true] {
        let (fixture, profile) = listing("listed-hidden");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        fail_and_leave_hidden();
        assert!(save_fails(&mut doc));
        hooks::clear();
        drop(doc);
        let book = PathBuf::from(resolved(&book));
        let hidden = publication::displaced_path(&book);
        fs::write(&book, EXTERNAL).unwrap();
        hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
        drop(fixture.reopen());
        hooks::clear();
        let before = fixture.beside();
        let failed = KeptCause::FailedSave;
        assert_eq!(told(&profile, &book), [(hidden.clone(), failed)]);
        assert_eq!(fixture.beside(), before);

        let first = book.with_file_name("Book (original).pdf");
        let mut kept = first.clone();
        if name_is_taken {
            fs::write(&first, EDIT_B).unwrap();
            kept = book.with_file_name("Book (original 2).pdf");
        }
        drop(fixture.reopen());
        assert_eq!(fs::read(&kept).unwrap(), ORIGINAL);
        assert!(!hidden.exists());
        assert!(told(&profile, &book).contains(&(kept, failed)));
        if name_is_taken {
            assert_eq!(fs::read(&first).unwrap(), EDIT_B);
        }
    }
}

/// The reader chose a free name, and an old version was hidden under it. No start puts it there.
#[test]
fn a_cut_save_to_a_free_name_does_not_bring_an_old_version_back() {
    let (fixture, profile) = listing("listed-free-name");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let free = PathBuf::from(resolved(&fixture.files.join("Free.pdf")));
    let hidden = publication::displaced_path(&free);
    fs::write(&hidden, EXTERNAL).unwrap();
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
    let state = doc.state();
    let cut = doc.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        save_as: Some(&free),
        save_as_expected: Expected::Missing,
        ..SaveOptions::default()
    });
    assert!(cut.is_err());
    hooks::clear();
    drop(doc);
    drop(fixture.reopen());
    assert!(!free.exists());
    assert_eq!(fs::read(&hidden).unwrap(), EXTERNAL);
    // The list names the place where it still is.
    assert_eq!(told(&profile, &free), [(hidden, KeptCause::FailedSave)]);
}

/// Where the list cannot be written, or not for good, the Save goes on and the window writes it afterwards.
#[test]
fn a_list_that_does_not_take_a_version_stops_no_save() {
    for is_synced_late in [false, true] {
        let (fixture, profile) = listing("listed-late");
        let list = kept_notices::path(&profile);
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        if is_synced_late {
            hooks::on("kept-synced", || Err(io::Error::other(drill::Forced)));
        } else {
            fs::create_dir(&list).unwrap();
        }
        let notice = save_notice_beside_a_change(&mut doc, &book);
        let kept = notice.kept.clone();
        assert!(!doc.state().dirty);
        assert!(kept_notices::note(&profile, &notice).is_err());
        hooks::clear();
        if !is_synced_late {
            fs::remove_dir(&list).unwrap();
        }
        let noted = kept_notices::note(&profile, &notice).unwrap();
        kept_notices::remember_noted(&profile, &notice, &noted).unwrap();
        assert_eq!(told(&profile, &book), [(kept, KeptCause::OtherProgram)]);
    }
}

/// Another file gets the name between the look and the move. It is not told as a version.
#[test]
fn a_name_that_another_file_takes_first_leaves_the_list() {
    let (fixture, profile) = listing("listed-taken");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let hidden = publication::displaced_path(&book);
    fs::write(&hidden, EXTERNAL).unwrap();
    let first = book.with_file_name("Book (original).pdf");
    let taken = first.clone();
    hooks::on("kept-listed", move || fs::write(&taken, EDIT_B));
    let cause = Some(KeptCause::FailedSave);
    let kept = publication::keep_original_beside(&hidden, &book, cause)
        .unwrap()
        .kept;
    hooks::clear();
    assert_eq!(kept, book.with_file_name("Book (original 2).pdf"));
    assert_eq!(told(&profile, &book), [(kept, KeptCause::FailedSave)]);
    assert_eq!(fs::read(&first).unwrap(), EDIT_B);
}

/// The list takes nothing during the Save, and the app ends before the window can try again.
#[test]
fn a_version_that_never_got_on_the_list_is_told_at_the_next_start() {
    let (fixture, profile) = listing("listed-never");
    let list = kept_notices::path(&profile);
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    fs::create_dir(&list).unwrap();
    append(&mut doc, EDIT_A);
    foreign::change_at("s4-checked", &book);
    let saved = save(&mut doc);
    assert!(
        matches!(
            saved,
            SaveResult::Saved {
                kept_original: Some(_),
                acknowledgment_error: None,
                ..
            }
        ),
        "{saved:?}"
    );
    hooks::clear();
    assert!(!doc.state().dirty, "the PDF is saved");
    drop(doc);
    fs::remove_dir(&list).unwrap();

    kept_notices::begin(&profile);
    let mut doc = fixture.reopen();
    assert!(!doc.state().dirty);
    let told = told(&profile, &book);
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].1, KeptCause::OtherProgram);
    let said = doc.take_kept_originals();
    let said: Vec<_> = said.into_iter().map(|it| (it.kept, it.cause)).collect();
    assert_eq!(said, told, "the start says so, with the true cause");
    // The obligation is met, so the start after that is quiet.
    drop(doc);
    assert!(fixture.reopen().take_kept_originals().is_empty());
    assert_ne!(fs::read(&told[0].0).unwrap(), ORIGINAL);
    assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
}

/// The list takes nothing, and the app ends right after a version got its name: before the Save, or after it failed.
#[test]
fn a_version_that_the_list_refuses_is_recorded_before_it_gets_its_name() {
    for is_failed_save in [false, true] {
        for name_is_taken in [false, true] {
            let (fixture, profile) = listing("listed-refused");
            let list = kept_notices::path(&profile);
            let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
            let mut doc = fixture.open_from(&book);
            fs::create_dir(&list).unwrap();
            append(&mut doc, EDIT_A);
            let first = book.with_file_name("Book (original).pdf");
            let mut kept = first.clone();
            if name_is_taken {
                // Between the look and the move.
                let first = first.clone();
                hooks::on("kept-listed", move || {
                    if !first.exists() {
                        fs::write(&first, EDIT_B)?;
                    }
                    Ok(())
                });
                kept = book.with_file_name("Book (original 2).pdf");
            }
            let version = if is_failed_save {
                hooks::on("s4-replaced", || Err(io::Error::other(drill::Forced)));
                ORIGINAL
            } else {
                fs::write(publication::displaced_path(&book), EXTERNAL).unwrap();
                EXTERNAL
            };
            let moved = kept.clone();
            hooks::on("commit", move || match moved.exists() {
                true => Err(io::Error::other(drill::Forced)),
                false => Ok(()),
            });
            assert!(save_fails(&mut doc));
            hooks::clear();
            drop(doc);
            assert_eq!(fs::read(&kept).unwrap(), version);

            fs::remove_dir(&list).unwrap();
            kept_notices::begin(&profile);
            drop(fixture.reopen());
            assert_eq!(
                told(&profile, &book),
                [(kept, KeptCause::FailedSave)],
                "failed={is_failed_save} taken={name_is_taken}"
            );
        }
    }
}

/// The list refuses, the record gets the proposed name, and the app ends before the move while another file takes it.
#[test]
fn a_cut_before_an_owed_move_does_not_name_another_file() {
    let (fixture, profile) = listing("listed-refused-cut");
    let list = kept_notices::path(&profile);
    let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
    let mut doc = fixture.open_from(&book);
    fs::create_dir(&list).unwrap();
    fs::write(publication::displaced_path(&book), EXTERNAL).unwrap();
    append(&mut doc, EDIT_A);
    let first = book.with_file_name("Book (original).pdf");
    let taken = first.clone();
    hooks::on("kept-listed", move || {
        fs::write(&taken, EDIT_B)?;
        Err(io::Error::other(drill::Forced))
    });
    assert!(save_fails(&mut doc));
    hooks::clear();
    drop(doc);
    assert_eq!(fs::read(&first).unwrap(), EDIT_B);

    fs::remove_dir(&list).unwrap();
    kept_notices::begin(&profile);
    drop(fixture.reopen());
    let second = book.with_file_name("Book (original 2).pdf");
    assert_eq!(fs::read(&first).unwrap(), EDIT_B);
    assert_eq!(fs::read(&second).unwrap(), EXTERNAL);
    assert_eq!(told(&profile, &book), [(second, KeptCause::FailedSave)]);
}

/// A cut before an owed move never announces another program's file at the proposed name even if the hidden
/// source was removed or changed before recovery.
#[test]
fn a_cut_before_an_owed_move_does_not_name_another_file_when_the_source_goes() {
    for source_removed in [true, false] {
        let (fixture, profile) = listing("listed-refused-gone");
        let list = kept_notices::path(&profile);
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let displaced = publication::displaced_path(&book);
        let mut doc = fixture.open_from(&book);
        fs::create_dir(&list).unwrap();
        fs::write(&displaced, EXTERNAL).unwrap();
        append(&mut doc, EDIT_A);
        let first = book.with_file_name("Book (original).pdf");
        let taken = first.clone();
        hooks::on("kept-listed", move || {
            fs::write(&taken, EDIT_B)?;
            Err(io::Error::other(drill::Forced))
        });
        assert!(save_fails(&mut doc));
        hooks::clear();
        drop(doc);

        if source_removed {
            fs::remove_file(&displaced).unwrap();
        } else {
            fs::write(&displaced, EDIT_A).unwrap();
        }
        fs::remove_dir(&list).unwrap();
        kept_notices::begin(&profile);
        drop(fixture.reopen());
        assert_eq!(fs::read(&first).unwrap(), EDIT_B);
        assert_eq!(told(&profile, &book), [], "source_removed={source_removed}");
    }
}

/// If the source witness cannot be read when the list refuses, no unconditional obligation is recorded and the
/// source stays unmoved.
#[test]
fn an_unreadable_source_does_not_leave_an_unconditional_obligation() {
    let (fixture, profile) = listing("listed-unreadable-source");
    let list = kept_notices::path(&profile);
    let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
    let displaced = publication::displaced_path(&book);
    let mut doc = fixture.open_from(&book);
    fs::create_dir(&list).unwrap();
    fs::write(&displaced, EXTERNAL).unwrap();
    append(&mut doc, EDIT_A);
    hooks::on("whole-read", || Err(io::Error::other(drill::Forced)));
    assert!(save_fails(&mut doc));
    hooks::clear();
    assert!(
        doc.snapshot().unsettled.is_none(),
        "unreadable source must not leave an owed record: {:?}",
        doc.snapshot().unsettled
    );
    assert_eq!(fs::read(&displaced).unwrap(), EXTERNAL);
    assert!(!book.with_file_name("Book (original).pdf").exists());
}

/// An uncertain move error keeps the obligation so recovery still announces the kept version; a failure proven
/// to be before the move removes the obligation.
#[test]
fn an_uncertain_move_error_keeps_the_obligation_until_recovery() {
    // Uncertain move error: the volume moved the file and still reported an error.
    {
        let (fixture, profile) = listing("listed-uncertain-move");
        let list = kept_notices::path(&profile);
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let displaced = publication::displaced_path(&book);
        let mut doc = fixture.open_from(&book);
        fs::create_dir(&list).unwrap();
        fs::write(&displaced, EXTERNAL).unwrap();
        append(&mut doc, EDIT_A);
        let first = book.with_file_name("Book (original).pdf");
        let (src, dst) = (displaced.clone(), first.clone());
        #[cfg(windows)]
        hooks::on("move-write-through", move || {
            fs::rename(&src, &dst)?;
            Err(io::Error::other(drill::Forced))
        });
        #[cfg(not(windows))]
        hooks::on("move-linked", move || {
            let _ = &dst;
            fs::remove_file(&src)?;
            Err(io::Error::other(drill::Forced))
        });
        assert!(save_fails(&mut doc));
        hooks::clear();
        assert_eq!(fs::read(&first).unwrap(), EXTERNAL);
        assert!(!displaced.exists());
        drop(doc);

        fs::remove_dir(&list).unwrap();
        kept_notices::begin(&profile);
        drop(fixture.reopen());
        assert_eq!(told(&profile, &book), [(first, KeptCause::FailedSave)]);
    }

    // Proven pre-move failure: source untouched, kept absent, parent reachable -> obligation cleared.
    {
        let (fixture, _profile) = listing("listed-pre-move-fail");
        let list = kept_notices::path(&_profile);
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let displaced = publication::displaced_path(&book);
        let mut doc = fixture.open_from(&book);
        fs::create_dir(&list).unwrap();
        fs::write(&displaced, EXTERNAL).unwrap();
        append(&mut doc, EDIT_A);
        for point in [
            "move-write-through",
            "move-hard-link",
            "move-exclusive-rename",
            "move-plain-rename",
        ] {
            hooks::on(point, || Err(io::Error::other(drill::Forced)));
        }
        assert!(save_fails(&mut doc));
        hooks::clear();
        assert!(
            doc.snapshot().unsettled.is_none(),
            "proven pre-move failure should clear obligation: {:?}",
            doc.snapshot().unsettled
        );
        assert_eq!(fs::read(&displaced).unwrap(), EXTERNAL);
        assert!(!book.with_file_name("Book (original).pdf").exists());
    }
}

/// An owed obligation is not dropped while the destination's parent folder is unreachable.
#[test]
fn an_owed_obligation_stays_while_the_parent_folder_is_unreachable() {
    let (fixture, profile) = listing("listed-parent-away");
    let list = kept_notices::path(&profile);
    let sub = fixture.files.join("share");
    fs::create_dir_all(&sub).unwrap();
    let book = sub.join("Book.pdf");
    fs::write(&book, ORIGINAL).unwrap();
    let book = PathBuf::from(resolved(&book));
    let displaced = publication::displaced_path(&book);
    let mut doc = fixture.open_from(&book);
    fs::create_dir(&list).unwrap();
    fs::write(&displaced, EXTERNAL).unwrap();
    append(&mut doc, EDIT_A);
    hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
    assert!(save_fails(&mut doc));
    hooks::clear();
    let mut record = doc.snapshot().unsettled.as_ref().unwrap()[0].clone();
    record.witness = None;
    drop(doc);

    let away = fixture.files.join("away");
    fs::rename(&sub, &away).unwrap();
    // Even without a publication witness on the owed record, an unreachable parent must fail settle.
    assert!(
        publication::settle(&record, None).is_err(),
        "settle must not accept missing files while parent folder is unreachable"
    );
    fs::remove_dir(&list).unwrap();
    kept_notices::begin(&profile);
    let reopened = fixture.reopen();
    assert!(
        reopened
            .snapshot()
            .unsettled
            .as_ref()
            .is_some_and(|left| !left.is_empty()),
        "obligation must stay while parent folder is away"
    );
    drop(reopened);

    fs::rename(&away, &sub).unwrap();
    kept_notices::begin(&profile);
    drop(fixture.reopen());
    let first = book.with_file_name("Book (original).pdf");
    assert_eq!(fs::read(&first).unwrap(), EXTERNAL);
    assert_eq!(told(&profile, &book), [(first, KeptCause::FailedSave)]);
}

/// The Save is done although neither the list nor the document's own record takes the version an earlier one left.
#[test]
fn a_finished_save_is_not_unsaved_because_an_earlier_version_is_owed() {
    let (fixture, profile) = listing("listed-owed");
    let list = kept_notices::path(&profile);
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    fs::create_dir(&list).unwrap();
    fs::write(publication::displaced_path(&book), EXTERNAL).unwrap();
    append(&mut doc, EDIT_A);
    let is_staged = std::rc::Rc::new(std::cell::Cell::new(false));
    let staged = is_staged.clone();
    hooks::on("s4-checked", move || {
        staged.set(true);
        Ok(())
    });
    hooks::on("commit", move || match is_staged.get() {
        true => Err(io::Error::other(drill::Forced)),
        false => Ok(()),
    });
    let saved = save(&mut doc);
    hooks::clear();
    assert!(matches!(saved, SaveResult::Saved { .. }), "{saved:?}");
    assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));

    // The next Saves write it down once, and go on without the list too.
    for _ in 0..2 {
        append(&mut doc, EDIT_B);
        let saved = save(&mut doc);
        assert!(matches!(saved, SaveResult::Saved { .. }), "{saved:?}");
        assert!(!doc.state().dirty);
        let owed = doc.snapshot().unsettled.clone().unwrap();
        assert_eq!(owed.len(), 1, "{owed:?}");
    }
    drop(doc);
    fs::remove_dir(&list).unwrap();
    kept_notices::begin(&profile);
    drop(fixture.reopen());
    let kept = fsio::resolve_destination(&book.with_file_name("Book (original).pdf")).unwrap();
    assert_eq!(
        told(&profile, &book),
        [(kept.clone(), KeptCause::FailedSave)]
    );
    assert_eq!(fs::read(&kept).unwrap(), EXTERNAL);
}

/// 0.1.637 reads only the plain key.
#[test]
fn the_old_app_finds_a_version_that_no_window_has_written_down() {
    let (fixture, profile) = listing("listed-plain");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let first = save_beside_a_change(&mut doc, &book);
    hooks::clear();
    let plain = || {
        let list = fs::read(kept_notices::path(&profile)).unwrap();
        let list: Value = serde_json::from_slice(&list).unwrap();
        let plain = list.get(kept_notices::normalize_key(&book));
        plain.map(|kept| PathBuf::from(kept.as_str().unwrap()))
    };
    assert_eq!(plain(), Some(first.clone()));
    // A second copy does not take the place of the first.
    let second = save_beside_a_change(&mut doc, &book);
    hooks::clear();
    assert_ne!(first, second);
    assert_eq!(plain(), Some(first));
}

/// A version can also wait under the name of a staged copy.
#[test]
fn a_version_still_at_its_staging_name_is_told_there() {
    let (fixture, profile) = listing("listed-staged");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let staged = book.with_file_name(".0123456789abcdef.tmp");
    fs::write(&staged, EXTERNAL).unwrap();
    hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
    let cause = Some(KeptCause::FailedSave);
    assert!(publication::keep_original_beside(&staged, &book, cause).is_err());
    hooks::clear();
    for _ in 0..2 {
        assert_eq!(
            told(&profile, &book),
            [(staged.clone(), KeptCause::FailedSave)]
        );
    }
}

/// A notice is about one copy, not about whatever has its name later.
#[test]
fn an_old_notice_does_not_dismiss_a_newer_copy_of_the_same_name() {
    let (fixture, profile) = listing("listed-older");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let hidden = publication::displaced_path(&book);
    let cause = Some(KeptCause::FailedSave);
    let keep = |bytes: &[u8]| {
        fs::write(&hidden, bytes).unwrap();
        publication::keep_original_beside(&hidden, &book, cause)
            .unwrap()
            .kept
    };
    let kept = keep(EXTERNAL);
    let old = kept_notices::find(&profile, &book).remove(0);
    fs::rename(&kept, kept.with_file_name("Mine.pdf")).unwrap();
    assert_eq!(keep(EDIT_B), kept);
    kept_notices::forget(&profile, &old).unwrap();
    assert_eq!(
        told(&profile, &book),
        [(kept.clone(), KeptCause::FailedSave)]
    );

    // Dismissing one that is still hidden leaves the others, which are only away.
    let mine = kept.with_file_name("Mine.pdf");
    fs::rename(&kept, &mine).unwrap();
    fs::write(&hidden, EDIT_A).unwrap();
    hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
    assert!(publication::keep_original_beside(&hidden, &book, cause).is_err());
    hooks::clear();
    let notice = kept_notices::find(&profile, &book).remove(0);
    assert_eq!(notice.kept, hidden);
    kept_notices::forget(&profile, &notice).unwrap();
    fs::rename(&mine, &kept).unwrap();
    assert_eq!(told(&profile, &book), [(kept, KeptCause::FailedSave)]);
}

/// Deleting a kept copy without dismissing it and later keeping another copy under the same name never lets
/// the earlier receipt come back after the newer notice is dismissed, including for a list that already holds
/// two receipts from an earlier build; an earlier receipt whose own hidden copy still exists stays.
#[test]
fn a_dismissed_notice_does_not_come_back_for_a_reused_kept_name() {
    // 1. Two successive Saves, deletion without dismissal, dismissal of the second copy, and restart.
    {
        let (fixture, profile) = listing("listed-reused-name");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let mut doc = fixture.open_from(&book);
        let first = save_beside_a_change(&mut doc, &book);
        hooks::clear();
        assert_eq!(
            told(&profile, &book),
            [(first.clone(), KeptCause::OtherProgram)]
        );
        // Reader deletes the copy without dismissing its notice.
        fs::remove_file(&first).unwrap();

        // A later failed Save keeps a different version under the now-free name.
        append(&mut doc, EDIT_B);
        fail_and_leave_hidden();
        assert!(save_fails(&mut doc));
        hooks::clear();
        drop(doc);
        fs::write(&book, EXTERNAL).unwrap();
        drop(fixture.reopen());

        let shown = kept_notices::find(&profile, &book);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0].kept, first);
        assert_eq!(shown[0].cause, KeptCause::FailedSave);
        let kept_bytes = fs::read(&first).unwrap();
        kept_notices::forget(&profile, &shown[0]).unwrap();

        // Restart: the earlier receipt must not come back for the newer copy.
        kept_notices::begin(&profile);
        drop(fixture.reopen());
        assert_eq!(told(&profile, &book), []);
        assert_eq!(fs::read(&first).unwrap(), kept_bytes);
    }

    // 2. An earlier receipt whose original hidden copy still exists is preserved when a new keep takes the name.
    {
        let (fixture, profile) = listing("listed-reused-preserves-hidden");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let staged = book.with_file_name(".0123456789abcdef.tmp");
        fs::write(&staged, EXTERNAL).unwrap();
        hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
        assert!(
            publication::keep_original_beside(&staged, &book, Some(KeptCause::FailedSave)).is_err()
        );
        hooks::clear();
        assert_eq!(
            told(&profile, &book),
            [(staged.clone(), KeptCause::FailedSave)]
        );

        let mut doc = fixture.open_from(&book);
        let kept = save_beside_a_change(&mut doc, &book);
        hooks::clear();
        let shown = kept_notices::find(&profile, &book);
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(
            shown
                .iter()
                .any(|it| it.kept == staged && it.cause == KeptCause::FailedSave)
        );
        let newer = shown
            .iter()
            .find(|it| it.kept == kept && it.cause == KeptCause::OtherProgram)
            .cloned()
            .unwrap();
        kept_notices::forget(&profile, &newer).unwrap();

        kept_notices::begin(&profile);
        assert_eq!(told(&profile, &book), [(staged, KeptCause::FailedSave)]);
    }

    // 3. Two receipts already in a list written by an earlier build (with `from` metadata or without `from`).
    for has_from in [true, false] {
        let (fixture, profile) = listing(&format!("listed-two-existing-{has_from}"));
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let kept = fsio::resolve_destination(&fixture.file("Book (original).pdf", EDIT_B)).unwrap();
        let hidden = publication::displaced_path(&book);
        let stale = fixture.file("Stale.pdf", EXTERNAL);
        let stale_fact = witness::path_fact(&stale).unwrap().unwrap();
        let current_fact = witness::path_fact(&kept).unwrap().unwrap();
        fs::remove_file(&stale).unwrap();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let pdf_key = kept_notices::normalize_key(&book);
        let kept_text = kept.to_string_lossy().into_owned();
        let hidden_text = hidden.to_string_lossy().into_owned();
        let record_key =
            |cause: &str, receipt: &str, seen: u64, plain: bool, fact: Option<&str>| {
                let from = fact.map(|fact| json!([&hidden_text, fact]));
                let record = json!({
                    "cause": cause,
                    "receipt": receipt,
                    "seen": seen,
                    "plain": plain,
                    "from": from,
                    "taken": false,
                })
                .to_string();
                format!("{pdf_key}\n{record}\n{kept_text}")
            };
        let mut entries = serde_json::Map::new();
        entries.insert(pdf_key.clone(), json!(&kept_text));
        entries.insert(
            record_key(
                "other-program",
                "1111111111111111",
                now_ms.saturating_sub(2_000),
                true,
                has_from.then_some(stale_fact.as_str()),
            ),
            json!(&kept_text),
        );
        entries.insert(
            record_key(
                "failed-save",
                "2222222222222222",
                now_ms.saturating_sub(1_000),
                false,
                has_from.then_some(current_fact.as_str()),
            ),
            json!(&kept_text),
        );
        fs::write(
            kept_notices::path(&profile),
            serde_json::Value::Object(entries).to_string(),
        )
        .unwrap();

        let shown = kept_notices::find(&profile, &book);
        assert_eq!(shown.len(), 1, "has_from={has_from}: {shown:?}");
        assert_eq!(shown[0].kept, kept);
        if has_from {
            assert_eq!(shown[0].cause, KeptCause::FailedSave);
            kept_notices::forget(&profile, &shown[0]).unwrap();
            kept_notices::begin(&profile);
            assert_eq!(
                told(&profile, &book),
                [],
                "stale receipt with a different recorded version must be retired on dismissal"
            );
        } else {
            assert_eq!(shown[0].cause, KeptCause::Unverified);
            kept_notices::forget(&profile, &shown[0]).unwrap();
            kept_notices::begin(&profile);
            let remaining = kept_notices::find(&profile, &book);
            assert_eq!(
                remaining,
                [KeptOriginal::new(
                    &book,
                    kept.clone(),
                    KeptCause::Unverified
                )],
                "without version evidence, the second receipt stays neutrally until dismissed"
            );
            kept_notices::forget(&profile, &remaining[0]).unwrap();
            assert_eq!(told(&profile, &book), []);
        }
    }
}

/// A version that cannot be proven (a crash between move and post-move record with a changed stamp or
/// unrelated file, or a timestamp change after recording) is still told for the visible copy with the neutral
/// unverified notice in all nine languages, without suggesting deletion; a proven copy keeps the existing notice.
#[test]
fn an_unproven_version_at_the_kept_name_is_still_told() {
    use crate::shell::catalog::{Strings, language};

    let shift_mtime = |path: &Path, secs: u64| {
        let later = std::time::SystemTime::now() + Duration::from_secs(secs);
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(later)
            .unwrap();
    };
    let assert_unverified_notice = |notice: &KeptOriginal| {
        assert_eq!(notice.cause, KeptCause::Unverified);
        let en = kept_notices::format_notice(notice, &Strings::new(language("en")));
        let path_text = notice.kept.display().to_string();
        assert!(en.contains(&path_text), "{en}");
        assert!(en.contains("could not check"), "{en}");
        assert!(en.to_lowercase().contains("compare"), "{en}");
        assert!(
            !en.to_lowercase().contains("delete") && !en.to_lowercase().contains("remove"),
            "unverified notice must not suggest deletion: {en}"
        );
    };

    // 1. Pre-move entry recorded, move completes without `established`, and the volume changes mtime
    // (or another program puts a different file at the visible name).
    {
        let (fixture, profile) = listing("listed-unproven-moved");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let hidden = publication::displaced_path(&book);
        let kept = book.with_file_name("Book (original).pdf");
        fs::write(&hidden, EXTERNAL).unwrap();
        let before = witness::path_fact(&hidden).unwrap().unwrap();
        hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
        assert!(
            publication::keep_original_beside(&hidden, &book, Some(KeptCause::OtherProgram))
                .is_err()
        );
        hooks::clear();

        fs::rename(&hidden, &kept).unwrap();
        shift_mtime(&kept, 60);
        let after = witness::path_fact(&kept).unwrap().unwrap();
        assert!(!witness::is_version(&after, &before));

        let shown = kept_notices::find(&profile, &book);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0].kept, kept);
        assert_unverified_notice(&shown[0]);
        kept_notices::forget(&profile, &shown[0]).unwrap();
        assert_eq!(told(&profile, &book), []);
    }

    // 2. Established copy keeps the existing notice while proven, then switches to the neutral unverified
    // notice once its metadata no longer matches, and stays dismissible.
    {
        let (fixture, profile) = listing("listed-unproven-restamped");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let mut doc = fixture.open_from(&book);
        let kept = save_beside_a_change(&mut doc, &book);
        hooks::clear();
        let proven = kept_notices::find(&profile, &book);
        assert_eq!(proven.len(), 1, "{proven:?}");
        assert_eq!(proven[0].cause, KeptCause::OtherProgram);
        let existing_text = kept_notices::format_notice(&proven[0], &Strings::new(language("en")));
        assert!(
            existing_text.contains("Another program changed this PDF"),
            "{existing_text}"
        );

        let before = witness::path_fact(&kept).unwrap().unwrap();
        shift_mtime(&kept, 120);
        let after = witness::path_fact(&kept).unwrap().unwrap();
        assert!(!witness::is_version(&after, &before));

        let shown = kept_notices::find(&profile, &book);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0].kept, kept);
        assert_unverified_notice(&shown[0]);

        // Every supported language renders the neutral unverified notice with the path and no delete word.
        let forbidden = [
            ("en", &["delete", "remove"][..]),
            ("de", &["löschen", "entfernen"][..]),
            ("es", &["eliminar", "borrar"][..]),
            ("fr", &["supprimer", "effacer"][..]),
            ("it", &["eliminare", "rimuovere", "cancellare"][..]),
            ("nl", &["verwijder", "wissen"][..]),
            ("pt", &["eliminar", "apagar", "remover"][..]),
            ("pt-BR", &["excluir", "apagar", "remover"][..]),
            ("ru", &["удалит", "удалят"][..]),
        ];
        let path_text = kept.display().to_string();
        for (code, words) in forbidden {
            let text = kept_notices::format_notice(&shown[0], &Strings::new(language(code)));
            assert!(text.contains(&path_text), "{code}: {text}");
            let lower = text.to_lowercase();
            for word in words {
                assert!(
                    !lower.contains(word),
                    "{code}: unverified notice must not suggest deletion ({word}): {text}"
                );
            }
        }

        kept_notices::forget(&profile, &shown[0]).unwrap();
        assert_eq!(told(&profile, &book), []);
    }
}

/// `note` writes name and receipt to the local list without asking any drive; `remember_noted` looks up the
/// version later under the bounded drive check.
#[test]
fn note_asks_no_drive_and_remember_noted_records_version_bounded() {
    let list_keys = |profile: &Path| -> Vec<String> {
        let raw = fs::read_to_string(kept_notices::path(profile)).unwrap();
        let map: serde_json::Map<String, Value> = serde_json::from_str(&raw).unwrap();
        map.into_iter().map(|(k, _)| k).collect()
    };

    // 1. Live drive: `note` writes no version fact; `remember_noted` populates it afterwards.
    {
        let (fixture, profile) = listing("listed-note-no-drive");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let kept =
            fsio::resolve_destination(&fixture.file("Book (original).pdf", EXTERNAL)).unwrap();
        let notice = KeptOriginal::new(&book, kept.clone(), KeptCause::FailedSave);

        let noted = kept_notices::note(&profile, &notice).unwrap();
        let after_note = list_keys(&profile);
        assert!(
            after_note.iter().any(|k| k.contains("Book (original).pdf")),
            "{after_note:?}"
        );
        assert!(
            !after_note.iter().any(|k| k.contains("\"version\":")),
            "note must not ask the drive for file metadata: {after_note:?}"
        );

        kept_notices::remember_noted(&profile, &notice, &noted).unwrap();
        let after_remember = list_keys(&profile);
        assert!(
            after_remember
                .iter()
                .any(|k| k.contains("\"version\":\"file-v2:")),
            "remember_noted should record the version when the drive answers: {after_remember:?}"
        );
        assert_eq!(told(&profile, &book), [(kept, KeptCause::FailedSave)]);
    }

    // 2. Silent drive: `note` writes locally without waiting, and `remember_noted` finishes bounded.
    {
        let (fixture, profile) = listing("listed-note-silent-drive");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let kept =
            fsio::resolve_destination(&fixture.file("Book (original).pdf", EXTERNAL)).unwrap();
        let notice = KeptOriginal::new(&book, kept.clone(), KeptCause::FailedSave);

        let dead = super::reach::drills::Dead::new(&kept);
        let noted = kept_notices::note(&profile, &notice).unwrap();
        let after_note = list_keys(&profile);
        assert!(
            !after_note.iter().any(|k| k.contains("\"version\":")),
            "{after_note:?}"
        );
        kept_notices::remember_noted(&profile, &notice, &noted).unwrap();
        let after_remember = list_keys(&profile);
        assert!(
            !after_remember.iter().any(|k| k.contains("\"version\":")),
            "{after_remember:?}"
        );
        drop(dead);
        super::reach::drills::next_start(&kept);

        // No version was recorded while the drive was silent, so the next start reports it as unverified.
        assert_eq!(told(&profile, &book), [(kept, KeptCause::Unverified)]);
    }
}

/// A hidden copy whose metadata cannot be read counts as present: neither a newer keep taking the visible name
/// nor dismissing that newer notice may retire the earlier receipt.
#[test]
fn an_unreadable_hidden_copy_is_not_retired_by_a_later_keep_or_dismissal() {
    // 1. Cross-platform: hidden path does not answer within the bounded drive check.
    {
        let (fixture, profile) = listing("listed-hidden-silent");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let staged = book.with_file_name(".0123456789abcdef.tmp");
        fs::write(&staged, EXTERNAL).unwrap();
        hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
        assert!(
            publication::keep_original_beside(&staged, &book, Some(KeptCause::FailedSave)).is_err()
        );
        hooks::clear();

        let dead = super::reach::drills::Dead::new(&staged);
        let mut doc = fixture.open_from(&book);
        let kept = save_beside_a_change(&mut doc, &book);
        hooks::clear();
        let shown = kept_notices::find(&profile, &book);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0].kept, kept);
        assert_eq!(shown[0].cause, KeptCause::OtherProgram);
        kept_notices::forget(&profile, &shown[0]).unwrap();
        drop(dead);
        super::reach::drills::next_start(&staged);

        kept_notices::begin(&profile);
        assert_eq!(told(&profile, &book), [(staged, KeptCause::FailedSave)]);
    }

    // 2. Unix: hidden file exists with unreadable permissions (PermissionDenied on open).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreMode<'a>(&'a Path);
        impl Drop for RestoreMode<'_> {
            fn drop(&mut self) {
                let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o644));
            }
        }

        let (fixture, profile) = listing("listed-hidden-unreadable");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let staged = book.with_file_name(".0123456789abcdef.tmp");
        fs::write(&staged, EXTERNAL).unwrap();
        hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
        assert!(
            publication::keep_original_beside(&staged, &book, Some(KeptCause::FailedSave)).is_err()
        );
        hooks::clear();

        let _restore = RestoreMode(&staged);
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&staged).is_ok() {
            // Running as root: permissions do not block open.
            return;
        }

        let mut doc = fixture.open_from(&book);
        let kept = save_beside_a_change(&mut doc, &book);
        hooks::clear();
        let shown = kept_notices::find(&profile, &book);
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(
            shown
                .iter()
                .any(|it| it.kept == staged && it.cause == KeptCause::Unverified)
        );
        let newer = shown
            .iter()
            .find(|it| it.kept == kept && it.cause == KeptCause::OtherProgram)
            .cloned()
            .unwrap();
        kept_notices::forget(&profile, &newer).unwrap();
        assert_eq!(
            told(&profile, &book),
            [(staged.clone(), KeptCause::Unverified)]
        );
        drop(_restore);

        kept_notices::begin(&profile);
        assert_eq!(told(&profile, &book), [(staged, KeptCause::FailedSave)]);
    }
}

/// Dismissing an older notice or finishing an older `remember_noted` while held at the list edit never erases
/// a newer Save's receipt for the same kept name, regardless of wall-clock `seen` timestamps.
#[test]
fn dismiss_and_remember_noted_held_at_list_edit_keep_a_newer_receipt() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    // 1. Dismiss held at the list edit while the kept file is removed and a newer Save records the same name.
    // Cover both a newer Save still before `established` (so both receipts sit in the list when dismiss retries)
    // and a completed Save.
    for finish_established in [false, true] {
        let (fixture, profile) = listing(&format!("listed-dismiss-race-{finish_established}"));
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let mut doc = fixture.open_from(&book);
        let kept = save_beside_a_change(&mut doc, &book);
        hooks::clear();
        let old = kept_notices::find(&profile, &book).remove(0);
        assert_eq!(old.kept, kept);

        let (paused_tx, paused_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let fired = Arc::new(AtomicBool::new(false));
        let profile_bg = profile.clone();
        let old_bg = old.clone();
        let fired_bg = fired.clone();
        let worker = std::thread::spawn(move || {
            hooks::on("kept-list-edited", move || {
                if !fired_bg.swap(true, Ordering::SeqCst) {
                    let _ = paused_tx.send(());
                    let _ = resume_rx.recv();
                }
                Ok(())
            });
            let result = kept_notices::forget(&profile_bg, &old_bg);
            hooks::clear();
            result
        });

        paused_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("dismiss should pause at list edit");

        // Remove the old kept file and let a newer Save record the same kept name.
        fs::remove_file(&kept).unwrap();
        let hidden = publication::displaced_path(&book);
        if finish_established {
            let kept2 = save_beside_a_change(&mut doc, &book);
            hooks::clear();
            assert_eq!(kept2, kept);
        } else {
            fs::write(&hidden, EDIT_B).unwrap();
            hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
            assert!(
                publication::keep_original_beside(&hidden, &book, Some(KeptCause::FailedSave))
                    .is_err()
            );
            hooks::clear();
            fs::rename(&hidden, &kept).unwrap();
        }

        resume_tx.send(()).unwrap();
        worker.join().unwrap().unwrap();

        let expected_cause = if finish_established {
            KeptCause::OtherProgram
        } else {
            KeptCause::FailedSave
        };
        let shown = kept_notices::find(&profile, &book);
        assert_eq!(
            shown.len(),
            1,
            "finish_established={finish_established}: newer receipt must survive: {shown:?}"
        );
        assert_eq!(shown[0].kept, kept);
        assert_eq!(shown[0].cause, expected_cause);
        kept_notices::forget(&profile, &shown[0]).unwrap();
        assert_eq!(told(&profile, &book), []);
    }

    // 2. `remember_noted` held at the list edit while the kept file is removed and a newer Save takes the name.
    {
        let (fixture, profile) = listing("listed-remember-noted-race");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let kept =
            fsio::resolve_destination(&fixture.file("Book (original).pdf", EXTERNAL)).unwrap();
        let first = KeptOriginal::new(&book, kept.clone(), KeptCause::FailedSave);
        let noted = kept_notices::note(&profile, &first).unwrap();

        let (paused_tx, paused_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let fired = Arc::new(AtomicBool::new(false));
        let profile_bg = profile.clone();
        let first_bg = first.clone();
        let fired_bg = fired.clone();
        let worker = std::thread::spawn(move || {
            hooks::on("kept-list-edited", move || {
                if !fired_bg.swap(true, Ordering::SeqCst) {
                    let _ = paused_tx.send(());
                    let _ = resume_rx.recv();
                }
                Ok(())
            });
            let result = kept_notices::remember_noted(&profile_bg, &first_bg, &noted);
            hooks::clear();
            result
        });

        paused_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("remember_noted should pause at list edit");

        fs::remove_file(&kept).unwrap();
        let hidden = publication::displaced_path(&book);
        fs::write(&hidden, EDIT_B).unwrap();
        hooks::on("kept-listed", || Err(io::Error::other(drill::Forced)));
        assert!(
            publication::keep_original_beside(&hidden, &book, Some(KeptCause::OtherProgram))
                .is_err()
        );
        hooks::clear();
        fs::rename(&hidden, &kept).unwrap();

        resume_tx.send(()).unwrap();
        worker.join().unwrap().unwrap();

        let shown = kept_notices::find(&profile, &book);
        assert_eq!(shown.len(), 1, "newer receipt must survive: {shown:?}");
        assert_eq!(shown[0].kept, kept);
        assert_eq!(shown[0].cause, KeptCause::OtherProgram);
        kept_notices::forget(&profile, &shown[0]).unwrap();
        // `first` carried no version fact proving its bytes were replaced, so it stays neutrally until dismissed.
        let remaining = kept_notices::find(&profile, &book);
        assert_eq!(remaining.len(), 1, "{remaining:?}");
        assert_eq!(remaining[0].kept, kept);
        assert_eq!(remaining[0].cause, KeptCause::Unverified);
        kept_notices::forget(&profile, &remaining[0]).unwrap();
        assert_eq!(told(&profile, &book), []);
    }

    // 3. Dismissal arriving before `note` writes the first record suppresses the later write, even on a silent drive.
    {
        let (fixture, profile) = listing("listed-dismiss-before-note");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let kept =
            fsio::resolve_destination(&fixture.file("Book (original).pdf", EXTERNAL)).unwrap();
        let notice = KeptOriginal::new(&book, kept.clone(), KeptCause::FailedSave);

        let dead_book = super::reach::drills::Dead::new(&book);
        let dead_kept = super::reach::drills::Dead::new(&kept);
        kept_notices::forget(&profile, &notice).unwrap();
        let noted = kept_notices::note(&profile, &notice).unwrap();
        kept_notices::remember_noted(&profile, &notice, &noted).unwrap();
        drop((dead_book, dead_kept));
        super::reach::drills::next_start(&book);
        super::reach::drills::next_start(&kept);

        assert_eq!(told(&profile, &book), []);
        let raw = fs::read_to_string(kept_notices::path(&profile)).unwrap_or_else(|_| "{}".into());
        assert!(
            !raw.contains("Book (original).pdf"),
            "dismissed receipt must not be written by a later note: {raw}"
        );
    }

    // 4. Positive version evidence governs supersession even when wall-clock `seen` jumps backwards.
    {
        let (fixture, profile) = listing("listed-evidence-over-clock");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let kept = fsio::resolve_destination(&fixture.file("Book (original).pdf", EDIT_B)).unwrap();
        let stale = fixture.file("Stale.pdf", EXTERNAL);
        let stale_fact = witness::path_fact(&stale).unwrap().unwrap();
        fs::remove_file(&stale).unwrap();
        let current_fact = witness::path_fact(&kept).unwrap().unwrap();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let pdf_key = kept_notices::normalize_key(&book);
        let kept_text = kept.to_string_lossy().into_owned();
        let record_key =
            |cause: &str, receipt: &str, seen: u64, plain: bool, version: Option<&str>| {
                let record = json!({
                    "cause": cause,
                    "receipt": receipt,
                    "seen": seen,
                    "plain": plain,
                    "from": null,
                    "version": version,
                    "taken": false,
                })
                .to_string();
                format!("{pdf_key}\n{record}\n{kept_text}")
            };
        let mut entries = serde_json::Map::new();
        entries.insert(pdf_key.clone(), json!(&kept_text));
        // Stale entry has a far-future `seen`; current version has an older `seen`.
        entries.insert(
            record_key(
                "other-program",
                "aaaa1111aaaa1111",
                now_ms + 60_000,
                true,
                Some(stale_fact.as_str()),
            ),
            json!(&kept_text),
        );
        entries.insert(
            record_key(
                "failed-save",
                "bbbb2222bbbb2222",
                now_ms.saturating_sub(60_000),
                false,
                Some(current_fact.as_str()),
            ),
            json!(&kept_text),
        );
        fs::write(
            kept_notices::path(&profile),
            serde_json::Value::Object(entries).to_string(),
        )
        .unwrap();

        let shown = kept_notices::find(&profile, &book);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0].cause, KeptCause::FailedSave);
        // Dismissing the proven current receipt retires the stale receipt despite its larger `seen`.
        kept_notices::forget(&profile, &shown[0]).unwrap();
        assert_eq!(told(&profile, &book), []);
    }
}

/// A deferred initial note whose copy was moved away before admission never attributes another save's bytes
/// to itself or retires the newer receipt, whether or not the deferred notice carried pre-move evidence.
#[test]
fn deferred_note_does_not_retire_a_newer_receipt() {
    for with_failed_expect in [true, false] {
        let (fixture, profile) = listing(&format!("listed-deferred-note-{with_failed_expect}"));
        let list = kept_notices::path(&profile);
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));

        let (kept, notice_a) = if with_failed_expect {
            // Antivirus / locked list: Save A's pre-move `expect` fails and Save A moves via its owed record.
            let mut doc = fixture.open_from(&book);
            fs::create_dir(&list).unwrap();
            append(&mut doc, EDIT_A);
            hooks::on("s4-replaced", || Err(io::Error::other(drill::Forced)));
            assert!(save_fails(&mut doc));
            hooks::clear();
            let notice_a = doc.take_kept_originals().remove(0);
            fs::remove_dir(&list).unwrap();
            let kept = notice_a.kept.clone();
            assert_eq!(kept, book.with_file_name("Book (original).pdf"));
            (kept, notice_a)
        } else {
            let kept =
                fsio::resolve_destination(&fixture.file("Book (original).pdf", EXTERNAL)).unwrap();
            let notice_a = KeptOriginal::new(&book, kept.clone(), KeptCause::OtherProgram);
            (kept, notice_a)
        };

        // A's first note is held back; A's copy is moved away; B is kept under the now-free name.
        fs::rename(&kept, book.with_file_name("Moved-A.pdf")).unwrap();
        let hidden = publication::displaced_path(&book);
        fs::write(&hidden, EDIT_B).unwrap();
        let kept_b = publication::keep_original_beside(&hidden, &book, Some(KeptCause::FailedSave))
            .unwrap()
            .kept;
        assert_eq!(kept_b, kept);

        // Now A's delayed note and normalization run, followed by dismissing A.
        let noted_a = kept_notices::note(&profile, &notice_a).unwrap();
        kept_notices::remember_noted(&profile, &notice_a, &noted_a).unwrap();
        kept_notices::forget(&profile, &notice_a).unwrap();

        // After a restart, B's notice must still be there with B's cause.
        kept_notices::begin(&profile);
        assert_eq!(
            told(&profile, &book),
            [(kept.clone(), KeptCause::FailedSave)],
            "with_failed_expect={with_failed_expect}: B's notice must survive A's late note and dismissal"
        );
    }
}

/// Absence of an `order` field is not proof of being older: an orderless entry written after an ordered
/// entry (for example by 0.2.0 or an older build) survives dismissal of the ordered entry and a later save.
#[test]
fn orderless_entry_written_after_ordered_entry_survives() {
    let (fixture, profile) = listing("listed-orderless-after-ordered");
    let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
    let kept = fsio::resolve_destination(&fixture.file("Book (original).pdf", EDIT_B)).unwrap();
    let current_fact = witness::path_fact(&kept).unwrap().unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let pdf_key = kept_notices::normalize_key(&book);
    let kept_text = kept.to_string_lossy().into_owned();

    let ordered = json!({
        "cause": "other-program",
        "receipt": "1111aaaa1111aaaa",
        "seen": now_ms.saturating_sub(2_000),
        "order": 1,
        "plain": true,
        "from": null,
        "version": current_fact,
        "taken": false,
    })
    .to_string();
    // Written later without `order` or `version`, as an older build writes its JSON struct.
    let orderless = json!({
        "cause": "failed-save",
        "receipt": "2222bbbb2222bbbb",
        "seen": now_ms,
        "plain": false,
        "from": null,
        "taken": false,
    })
    .to_string();
    let mut entries = serde_json::Map::new();
    entries.insert(pdf_key.clone(), json!(&kept_text));
    entries.insert(
        format!("{pdf_key}\n{ordered}\n{kept_text}"),
        json!(&kept_text),
    );
    entries.insert(
        format!("{pdf_key}\n{orderless}\n{kept_text}"),
        json!(&kept_text),
    );
    fs::write(
        kept_notices::path(&profile),
        serde_json::Value::Object(entries).to_string(),
    )
    .unwrap();

    // Dismissing the ordered, proven entry leaves the orderless entry intact and told neutrally.
    let shown = kept_notices::find(&profile, &book);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].cause, KeptCause::OtherProgram);
    kept_notices::forget(&profile, &shown[0]).unwrap();

    kept_notices::begin(&profile);
    let after = kept_notices::find(&profile, &book);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after[0].kept, kept);
    assert_eq!(after[0].cause, KeptCause::Unverified);

    // A newer save taking the same visible name also keeps the orderless entry until it is dismissed itself.
    fs::remove_file(&kept).unwrap();
    let mut doc = fixture.open_from(&book);
    assert_eq!(save_beside_a_change(&mut doc, &book), kept);
    hooks::clear();
    let proven = kept_notices::find(&profile, &book);
    assert_eq!(proven.len(), 1, "{proven:?}");
    assert_eq!(proven[0].cause, KeptCause::OtherProgram);
    kept_notices::forget(&profile, &proven[0]).unwrap();

    kept_notices::begin(&profile);
    let surviving = kept_notices::find(&profile, &book);
    assert_eq!(surviving.len(), 1, "{surviving:?}");
    assert_eq!(surviving[0].cause, KeptCause::Unverified);
    kept_notices::forget(&profile, &surviving[0]).unwrap();
    assert_eq!(told(&profile, &book), []);
}

/// A deferred note never adopts a competing 0.2.0 plain entry's version or retires it: whether A's pre-move
/// fact is unavailable, differs from B, or has equal size and modification time with different bytes.
#[test]
fn deferred_note_without_fact_or_with_equal_size_and_time_keeps_plain_020_entry() {
    #[derive(Clone, Copy)]
    enum Case {
        NoFact,
        KnownDifferent,
        EqualSizeAndTime,
    }
    for (label, case) in [
        ("no-fact", Case::NoFact),
        ("known-diff", Case::KnownDifferent),
        ("equal-size-time", Case::EqualSizeAndTime),
    ] {
        let (fixture, profile) = listing(&format!("listed-020-plain-{label}"));
        let list = kept_notices::path(&profile);
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));

        let (kept, notice_a, bytes_a) = match case {
            Case::NoFact => {
                let kept =
                    fsio::resolve_destination(&fixture.file("Book (original).pdf", EXTERNAL))
                        .unwrap();
                let notice_a = KeptOriginal::new(&book, kept.clone(), KeptCause::OtherProgram);
                (kept, notice_a, EXTERNAL.to_vec())
            }
            Case::KnownDifferent | Case::EqualSizeAndTime => {
                let mut doc = fixture.open_from(&book);
                fs::create_dir(&list).unwrap();
                append(&mut doc, EDIT_A);
                hooks::on("s4-replaced", || Err(io::Error::other(drill::Forced)));
                assert!(save_fails(&mut doc));
                hooks::clear();
                let notice_a = doc.take_kept_originals().remove(0);
                fs::remove_dir(&list).unwrap();
                let kept = notice_a.kept.clone();
                assert_eq!(kept, book.with_file_name("Book (original).pdf"));
                (kept, notice_a, ORIGINAL.to_vec())
            }
        };

        let mtime_a = fs::metadata(&kept).unwrap().modified().unwrap();
        let fact_a = witness::path_fact(&kept).unwrap().unwrap();
        fs::rename(&kept, book.with_file_name("Moved-A.pdf")).unwrap();

        match case {
            Case::EqualSizeAndTime => {
                let mut bytes_b = bytes_a.clone();
                bytes_b[12] = b'X';
                assert_ne!(bytes_b, bytes_a);
                fs::write(&kept, &bytes_b).unwrap();
                fs::OpenOptions::new()
                    .write(true)
                    .open(&kept)
                    .unwrap()
                    .set_modified(mtime_a)
                    .unwrap();
                let fact_b = witness::path_fact(&kept).unwrap().unwrap();
                assert!(
                    witness::is_version(&fact_b, &fact_a),
                    "equal size and mtime on same volume must exercise renumbering check: {fact_a} vs {fact_b}"
                );
            }
            Case::NoFact | Case::KnownDifferent => {
                fs::write(&kept, EDIT_B).unwrap();
            }
        }

        // 0.2.0 keeps B under the now-free visible name with an ordinary plain entry (no receipt).
        let plain_020 = json!({ kept_notices::normalize_key(&book): kept.to_string_lossy() });
        fs::write(&list, plain_020.to_string()).unwrap();

        // A's delayed note and normalization run, followed by dismissing A.
        let noted_a = kept_notices::note(&profile, &notice_a).unwrap();
        kept_notices::remember_noted(&profile, &notice_a, &noted_a).unwrap();
        kept_notices::forget(&profile, &notice_a).unwrap();

        // After a restart, 0.2.0's plain notice for B must still be there.
        kept_notices::begin(&profile);
        assert_eq!(
            told(&profile, &book),
            [(kept, KeptCause::OtherProgram)],
            "case={label}: 0.2.0 plain entry for B must survive A's late note and dismissal"
        );
    }
}

/// One repeated Save on an ordinary disk still leaves a single notice, and Dismiss stays dismissed after restart.
#[test]
fn repeated_save_on_ordinary_disk_leaves_one_notice_and_dismiss_survives_restart() {
    let (fixture, profile) = listing("listed-repeated-ordinary");
    let list = kept_notices::path(&profile);
    let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
    let mut doc = fixture.open_from(&book);

    // First Save keeps Book (original).pdf, and window note/remember_noted does not duplicate it.
    let notice_1 = save_notice_beside_a_change(&mut doc, &book);
    let kept = notice_1.kept.clone();
    hooks::clear();
    let noted_1 = kept_notices::note(&profile, &notice_1).unwrap();
    kept_notices::remember_noted(&profile, &notice_1, &noted_1).unwrap();
    assert_eq!(
        told(&profile, &book),
        [(kept.clone(), KeptCause::OtherProgram)]
    );
    let raw_1: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
    assert_eq!(raw_1.len(), 2, "plain key + one receipt record: {raw_1:?}");

    // Move first copy away and repeat Save beside another external change taking the same name.
    fs::rename(&kept, book.with_file_name("First-away.pdf")).unwrap();
    append(&mut doc, EDIT_B);
    let book_2 = book.clone();
    hooks::on("s4-checked", move || fs::write(&book_2, EDIT_B));
    let SaveResult::Saved {
        kept_original: Some(notice_2),
        acknowledgment_error: None,
        ..
    } = save(&mut doc)
    else {
        panic!("second Save kept nothing");
    };
    hooks::clear();
    assert_eq!(notice_2.kept, kept);
    let noted_2 = kept_notices::note(&profile, &notice_2).unwrap();
    kept_notices::remember_noted(&profile, &notice_2, &noted_2).unwrap();
    let shown = kept_notices::find(&profile, &book);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].kept, kept);
    assert_eq!(shown[0].cause, KeptCause::OtherProgram);
    let raw_2: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
    assert_eq!(
        raw_2.len(),
        2,
        "superseded receipt must retire on an ordinary disk: {raw_2:?}"
    );

    // Dismissing once leaves nothing on disk, and stays dismissed after a restart.
    kept_notices::forget(&profile, &shown[0]).unwrap();
    assert_eq!(told(&profile, &book), []);
    let raw_after: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
    assert!(raw_after.is_empty(), "{raw_after:?}");

    kept_notices::begin(&profile);
    assert_eq!(told(&profile, &book), []);
}

/// 0.1.637 gives its notices no receipt. One of them is not about what this app keeps under the name later.
#[test]
fn a_notice_of_the_old_app_does_not_dismiss_a_newer_copy_of_the_same_name() {
    let (fixture, profile) = listing("listed-older-app");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let kept = fixture.file("Book (original).pdf", EXTERNAL);
    let kept = fsio::resolve_destination(&kept).unwrap();
    let list = json!({ kept_notices::normalize_key(&book): &kept });
    fs::write(kept_notices::path(&profile), list.to_string()).unwrap();
    let old = kept_notices::find(&profile, &book).remove(0);
    assert_eq!(old.kept, kept);
    fs::rename(&kept, kept.with_file_name("Mine.pdf")).unwrap();

    let mut doc = fixture.open_from(&book);
    let notice = save_notice_beside_a_change(&mut doc, &book);
    assert_eq!(notice.kept, kept);
    hooks::clear();
    let noted = kept_notices::note(&profile, &notice).unwrap();
    kept_notices::remember_noted(&profile, &notice, &noted).unwrap();
    kept_notices::forget(&profile, &old).unwrap();
    assert_eq!(told(&profile, &book), [(kept, KeptCause::OtherProgram)]);
    kept_notices::forget(&profile, &notice).unwrap();
    assert_eq!(told(&profile, &book), []);
}

/// Two workers in the same app keep and reuse the exact same `(original)` name one after another.
/// Each move and each settle carries its own receipt directly out of the sibling lock with no
/// path-keyed lookup, so dismissing the earlier worker's notice never retires the newer copy.
#[test]
fn two_workers_reusing_a_kept_name_carry_their_own_receipts() {
    use std::sync::mpsc;

    // 1. Direct Save move on worker 1, then another move on worker 2 reusing the freed name.
    {
        let (fixture, profile) = listing("two-workers-save");
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let kept = book.with_file_name("Book (original).pdf");
        let store = fixture.store.clone();
        let (moved_tx, moved_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();

        let w1_profile = profile.clone();
        let w1_book = book.clone();
        let worker_1 = std::thread::spawn(move || {
            kept_notices::begin(&w1_profile);
            let mut doc = DocumentDirectory::create(
                &store,
                Name::File("Book.pdf"),
                Some("w1".into()),
                Init::Destination(&w1_book),
            )
            .unwrap();
            let notice_a = save_notice_beside_a_change(&mut doc, &w1_book);
            hooks::clear();
            moved_tx.send(notice_a.kept.clone()).unwrap();
            resume_rx.recv().unwrap();
            let noted_a = kept_notices::note(&w1_profile, &notice_a).unwrap();
            kept_notices::remember_noted(&w1_profile, &notice_a, &noted_a).unwrap();
            kept_notices::forget(&w1_profile, &notice_a).unwrap();
            notice_a
        });

        let kept_a = moved_rx.recv().unwrap();
        assert_eq!(kept_a, kept);
        fs::rename(&kept, book.with_file_name("Moved-A.pdf")).unwrap();

        let w2_profile = profile.clone();
        let w2_book = book.clone();
        let worker_2 = std::thread::spawn(move || {
            kept_notices::begin(&w2_profile);
            let hidden = publication::displaced_path(&w2_book);
            fs::write(&hidden, EDIT_B).unwrap();
            let notice_b =
                publication::keep_original_beside(&hidden, &w2_book, Some(KeptCause::FailedSave))
                    .unwrap();
            let noted_b = kept_notices::note(&w2_profile, &notice_b).unwrap();
            kept_notices::remember_noted(&w2_profile, &notice_b, &noted_b).unwrap();
            notice_b
        });
        let notice_b = worker_2.join().unwrap();
        assert_eq!(notice_b.kept, kept);

        resume_tx.send(()).unwrap();
        let notice_a = worker_1.join().unwrap();
        assert!(!notice_a.same_receipt(&notice_b));

        kept_notices::begin(&profile);
        assert_eq!(
            told(&profile, &book),
            [(kept.clone(), KeptCause::FailedSave)],
            "worker 2's receipt must survive worker 1's delayed note and dismissal"
        );
        kept_notices::forget(&profile, &notice_b).unwrap();
        assert_eq!(told(&profile, &book), []);
    }

    // 2. Startup recovery (`publication::settle`) on worker 1, then another move on worker 2 reusing the name.
    {
        let (fixture, profile) = listing("two-workers-settle");
        let list = kept_notices::path(&profile);
        let book = PathBuf::from(resolved(&fixture.file("Book.pdf", ORIGINAL)));
        let kept = book.with_file_name("Book (original).pdf");
        let mut doc = fixture.open_from(&book);
        fs::create_dir(&list).unwrap();
        append(&mut doc, EDIT_A);
        hooks::on("s4-replaced", || Err(io::Error::other(drill::Forced)));
        assert!(save_fails(&mut doc));
        hooks::clear();
        drop(doc);
        fs::remove_dir(&list).unwrap();

        let store = fixture.store.clone();
        let (settled_tx, settled_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let w1_profile = profile.clone();
        let worker_1 = std::thread::spawn(move || {
            kept_notices::begin(&w1_profile);
            let mut opened = DocumentDirectory::open(&store, "doc").unwrap();
            let notice_a = opened.take_kept_originals().remove(0);
            settled_tx.send(notice_a.kept.clone()).unwrap();
            resume_rx.recv().unwrap();
            let noted_a = kept_notices::note(&w1_profile, &notice_a).unwrap();
            kept_notices::remember_noted(&w1_profile, &notice_a, &noted_a).unwrap();
            kept_notices::forget(&w1_profile, &notice_a).unwrap();
            notice_a
        });

        assert_eq!(settled_rx.recv().unwrap(), kept);
        fs::rename(&kept, book.with_file_name("Moved-Settle-A.pdf")).unwrap();

        let w2_profile = profile.clone();
        let w2_book = book.clone();
        let worker_2 = std::thread::spawn(move || {
            kept_notices::begin(&w2_profile);
            let hidden = publication::displaced_path(&w2_book);
            fs::write(&hidden, EDIT_B).unwrap();
            publication::keep_original_beside(&hidden, &w2_book, Some(KeptCause::OtherProgram))
                .unwrap()
        });
        let notice_b = worker_2.join().unwrap();
        assert_eq!(notice_b.kept, kept);

        resume_tx.send(()).unwrap();
        let notice_a = worker_1.join().unwrap();
        assert!(!notice_a.same_receipt(&notice_b));

        kept_notices::begin(&profile);
        assert_eq!(
            told(&profile, &book),
            [(kept, KeptCause::OtherProgram)],
            "settled receipt A must not retire worker 2's receipt B"
        );
        kept_notices::forget(&profile, &notice_b).unwrap();
        assert_eq!(told(&profile, &book), []);
    }
}

/// Another volume can stand at the same place for a while, and a copy can be moved and put back.
#[test]
fn a_copy_that_is_away_for_a_while_is_told_again() {
    let (fixture, profile) = listing("listed-away");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let kept = save_beside_a_change(&mut doc, &book);
    hooks::clear();
    let away = kept.with_file_name("Away.pdf");
    fs::rename(&kept, &away).unwrap();
    assert_eq!(told(&profile, &book), []);
    fs::rename(&away, &kept).unwrap();
    assert_eq!(told(&profile, &book), [(kept, KeptCause::OtherProgram)]);
}

/// A drive that hangs does not keep another file from being saved.
#[cfg(unix)]
#[test]
fn another_file_is_saved_while_a_save_hangs_in_its_drive() {
    let (fixture, mut child) = after_a_late_step("other-saved", "s4-displace");
    super::name_locks::begin(&fixture.base.join("profile-copy"));
    let second = Store::open(&fixture.base.join("second")).unwrap();
    let other = fixture.file("Other.pdf", ORIGINAL);
    assert_saved(&save(&mut elsewhere(&second, "other", &other)));
    assert_eq!(fs::read(&other).unwrap(), concat(&[ORIGINAL, EDIT_B]));
    fs::write(fixture.base.join("opened"), b"").unwrap();
    assert!(child.wait().unwrap().success());
}

/// Another file gets the made-up name at the last moment, on a volume with and without a step that replaces nothing.
#[test]
fn a_copy_never_replaces_a_file_that_appears_at_the_last_moment() {
    for can_create in [true, false] {
        let fixture = Fixture::new(&format!("copy-arrival-{can_create}"));
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        if !can_create {
            refuse_moves(&["move-hard-link", "move-exclusive-rename"]);
        }
        let record = fixture.doc_dir().join(manifest::MANIFEST_NAME);
        let arrived = std::rc::Rc::new(std::cell::RefCell::new(PathBuf::new()));
        let seen = arrived.clone();
        hooks::on("s4-checked", move || {
            let record: Value = serde_json::from_slice(&fs::read(&record)?)?;
            let name = record["pendingPublish"]["destination"].as_str().unwrap();
            *seen.borrow_mut() = name.into();
            fs::write(name, EXTERNAL)
        });
        let refused = save_a_copy(&mut doc, &book);
        hooks::clear();
        assert!(matches!(refused, Err(StoreError::NameTaken)), "{refused:?}");
        let arrived = arrived.borrow().clone();
        assert_ne!(arrived, book);
        assert_eq!(fs::read(&arrived).unwrap(), EXTERNAL);
        assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
        assert!(doc.state().dirty);
        // The next try has another name.
        let copy = save_a_copy(&mut doc, &book).unwrap();
        assert_ne!(copy, arrived);
        assert_eq!(fs::read(&copy).unwrap(), concat(&[ORIGINAL, EDIT_A]));
        assert_eq!(fs::read(&arrived).unwrap(), EXTERNAL);
    }
}

/// The state folder can be on a drive of its own, which does not answer.
#[test]
fn a_lock_whose_drive_is_silent_ends_in_time_and_counts_as_unusable() {
    use super::{lease, name_locks, reach::drills};
    let fixture = Fixture::new("locks-silent");
    let state = fixture.base.join("state");
    name_locks::begin(&state);
    let drive = drills::Dead::new(&state);
    let since = Instant::now();
    let refused = lease::lock_destination(&fixture.files.join("Book.pdf"));
    assert_eq!(name_locks::unknown(&refused.err().unwrap()), Some(&*state));
    let (_, lock) = lease::fresh(&fixture.files.join("Book.pdf")).unwrap();
    assert!(lock.is_none());
    // chance-ok: an end in time is what is tested, with a drive that never answers
    assert!(since.elapsed() < Duration::from_secs(20));
    drive.answer();
    drills::next_start(&state);
    lease::lock_destination(&fixture.files.join("Book.pdf")).unwrap();
}

#[cfg(unix)]
const AT_ONCE: &str = "EVB_TEST_AT_ONCE";
#[cfg(unix)]
const ROUNDS: usize = 300;

/// Takes the same file again and again, as fast as it can.
#[cfg(unix)]
#[test]
fn at_once_child() {
    if let Some(base) = std::env::var_os(AT_ONCE).map(PathBuf::from) {
        assert_eq!(take_at_once(&base, "child", "parent"), ROUNDS);
    }
}

/// How often this process got the file. Never while the other one had it.
#[cfg(unix)]
fn take_at_once(base: &Path, me: &str, other: &str) -> usize {
    use super::{lease, name_locks};
    name_locks::begin(&base.join("state"));
    fs::write(base.join(me), b"").unwrap();
    wait_for(&base.join(other));
    let (file, taken) = (base.join("Book.pdf"), base.join("taken"));
    let mut got = 0;
    for _ in 0..ROUNDS {
        if let Ok(_lock) = lease::lock_destination(&file) {
            got += 1;
            fs::File::create_new(&taken).expect("the other process has the file too");
            std::thread::yield_now();
            fs::remove_file(&taken).unwrap();
        }
    }
    got
}

/// Each waits for the other, so both get the file every time.
#[cfg(unix)]
#[test]
fn two_processes_never_have_one_file_at_once_and_none_goes_without_it() {
    let fixture = Fixture::new("at-once");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "store::tests::at_once_child"])
        .env(AT_ONCE, &fixture.base)
        .spawn()
        .unwrap();
    let got = take_at_once(&fixture.base, "parent", "child");
    assert!(child.wait().unwrap().success());
    assert_eq!(got, ROUNDS);
}

/// The short name that Windows gives a file leads to the long one, which the file keeps after a Save.
#[cfg(windows)]
#[test]
fn a_save_by_the_short_name_keeps_the_long_one() {
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let fixture = Fixture::new("short-name");
    let long = PathBuf::from(resolved(&fixture.file("A long name.pdf", ORIGINAL)));
    let path = super::fsio::wide(&long).unwrap();
    let mut short = [0u16; 1024];
    // SAFETY: the path ends with a zero, and the buffer has the length that is given.
    let length = unsafe { GetShortPathNameW(path.as_ptr(), short.as_mut_ptr(), 1024) };
    assert!((1..1024).contains(&length), "{length}");
    let short = PathBuf::from(String::from_utf16_lossy(&short[..length as usize]));
    let short = long.with_file_name(short.file_name().unwrap());
    // Without one this test would prove nothing, so it does not pass there.
    assert_ne!(
        short, long,
        "the volume of the temporary folder gives no short names"
    );
    assert_eq!(resolved(&short), long.to_string_lossy());
    let slots = super::place::slots(&[&short]).unwrap();
    assert_eq!(slots.len(), 2);
    assert!(slots.is_superset(&super::place::slots(&[&long]).unwrap()));
    let mut doc = fixture.open_from(&short);
    append(&mut doc, EDIT_A);
    assert_saved(&save(&mut doc));
    assert_eq!(fixture.beside(), ["A long name.pdf"]);
    assert_eq!(fs::read(&long).unwrap(), concat(&[ORIGINAL, EDIT_A]));
}

/// The folder answers from memory, and its list never comes.
#[test]
fn a_look_for_what_a_save_left_has_a_plain_limit() {
    use super::{publication, reach::drills};
    let fixture = Fixture::new("left-silent");
    let book = fixture.file("Book.pdf", ORIGINAL);
    assert!(!publication::may_have_left(book.to_str().unwrap(), None));
    let drive = drills::Dead::in_reads(&fixture.files);
    let since = std::time::Instant::now();
    assert!(publication::may_have_left(book.to_str().unwrap(), None));
    // chance-ok: an end in time is what is tested, with a drive that never answers
    assert!(since.elapsed() < Duration::from_secs(8));
    // The next one in that folder does not wait again.
    let since = std::time::Instant::now();
    assert!(publication::may_have_left(book.to_str().unwrap(), None));
    // chance-ok: no second wait is what is tested; one takes 2 s
    assert!(since.elapsed() < Duration::from_secs(1));
    drive.answer();
    drills::next_start(&fixture.files);
}

#[test]
fn copy_new_keeps_a_late_regular_file_and_a_late_directory_at_its_target() {
    let fixture = Fixture::new("copy-new-late");
    let source = fixture.file("Source.pdf", ORIGINAL);

    for no_clone in [false, true] {
        fsio::NO_CLONE.set(no_clone);

        // Late regular file appearing between the absence check and creation.
        let target = fixture.files.join(format!("late-file-{no_clone}.pdf"));
        let placed = target.clone();
        hooks::on("copy-new-checked", move || fs::write(&placed, EXTERNAL));
        let error = fsio::copy_new(&source, &target).unwrap_err();
        hooks::clear();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), EXTERNAL);

        // Late directory appearing between the absence check and creation.
        let dir = fixture.files.join(format!("late-dir-{no_clone}.pdf"));
        let placed_dir = dir.clone();
        hooks::on("copy-new-checked", move || {
            fs::create_dir(&placed_dir)?;
            fs::write(placed_dir.join("child"), EXTERNAL)
        });
        assert!(fsio::copy_new(&source, &dir).is_err());
        hooks::clear();
        assert!(dir.is_dir());
        assert_eq!(fs::read(dir.join("child")).unwrap(), EXTERNAL);
    }

    // An interrupted copy that this call created is still cleaned up.
    fsio::NO_CLONE.set(true);
    let partial = fixture.files.join("interrupted.pdf");
    hooks::on("piece-copied", || Err(io::Error::other(drill::Forced)));
    assert!(fsio::copy_new(&source, &partial).is_err());
    hooks::clear();
    fsio::NO_CLONE.set(false);
    assert!(!partial.exists());
}

#[test]
fn write_atomic_keeps_an_existing_temp_file_and_cleans_its_own() {
    let fixture = Fixture::new("write-atomic-collision");
    let target = fixture.files.join("state.json");
    fsio::FIXED_HEX.set(Some(0x11));
    let mut name = target.file_name().unwrap().to_os_string();
    name.push(format!(".{}.tmp", fsio::random_uuid()));
    let temp = fixture.files.join(name);
    fs::write(&temp, EXTERNAL).unwrap();
    let error = fsio::write_atomic(&target, EDIT_A).unwrap_err();
    fsio::FIXED_HEX.set(None);
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&temp).unwrap(), EXTERNAL);
    assert!(!target.exists());

    fs::remove_file(&temp).unwrap();
    fsio::FIXED_HEX.set(Some(0x22));
    let mut own_name = target.file_name().unwrap().to_os_string();
    own_name.push(format!(".{}.tmp", fsio::random_uuid()));
    let own_temp = fixture.files.join(own_name);
    hooks::on("manifest-temp-written", || {
        Err(io::Error::other(drill::Forced))
    });
    assert!(fsio::write_atomic(&target, EDIT_A).is_err());
    hooks::clear();
    fsio::FIXED_HEX.set(None);
    assert!(!own_temp.exists());
    assert!(!target.exists());
}

#[test]
fn place_copy_keeps_an_existing_temp_file_and_cleans_its_own() {
    let fixture = Fixture::new("place-copy-collision");
    let source = fixture.file("Source.pdf", ORIGINAL);
    let target = fixture.files.join("Working.pdf");
    fsio::FIXED_HEX.set(Some(0x33));
    let mut name = target.file_name().unwrap().to_os_string();
    name.push(format!(".{}.tmp", fsio::random_uuid()));
    let temp = fixture.files.join(name);
    fs::write(&temp, EXTERNAL).unwrap();
    let error = fsio::copy_new_working(&source, &target).unwrap_err();
    fsio::FIXED_HEX.set(None);
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&temp).unwrap(), EXTERNAL);
    assert!(!target.exists());

    // When copy succeeds but target already exists, our created temp is cleaned and target stays.
    fs::remove_file(&temp).unwrap();
    fs::write(&target, EXTERNAL).unwrap();
    fsio::FIXED_HEX.set(Some(0x44));
    let mut own_name = target.file_name().unwrap().to_os_string();
    own_name.push(format!(".{}.tmp", fsio::random_uuid()));
    let own_temp = fixture.files.join(own_name);
    assert!(fsio::copy_new_working(&source, &target).is_err());
    fsio::FIXED_HEX.set(None);
    assert!(!own_temp.exists());
    assert_eq!(fs::read(&target).unwrap(), EXTERNAL);
}

#[test]
fn a_failed_exclusive_revision_creation_keeps_an_existing_entry_and_cleans_its_own() {
    use std::io::Write;

    let fixture = Fixture::new("revision-exclusive");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let first = append(&mut doc, EDIT_A);
    let expected = Some(first.id);
    let next = doc.snapshot().next;
    let target = fixture.doc_dir().join(format!("r{next}.pdf"));

    // Existing regular file at the next revision path must survive failed exclusive creation.
    fs::write(&target, EXTERNAL).unwrap();
    assert!(
        doc.mutate(
            expected,
            Mutation::new(Change::Rewrite {
                source: Source::Bytes(EDIT_B),
                imported: false,
                open_only: false,
                destination: None,
            }),
        )
        .is_err()
    );
    assert_eq!(fs::read(&target).unwrap(), EXTERNAL);

    // Existing directory at the next revision path must also survive.
    fs::remove_file(&target).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("child"), EXTERNAL).unwrap();
    assert!(
        doc.mutate(
            expected,
            Mutation::new(Change::Rewrite {
                source: Source::Bytes(EDIT_B),
                imported: false,
                open_only: false,
                destination: None,
            }),
        )
        .is_err()
    );
    assert!(target.is_dir());
    assert_eq!(fs::read(target.join("child")).unwrap(), EXTERNAL);

    // A writer failure after exclusive creation still cleans up the partial file we created.
    fs::remove_dir_all(&target).unwrap();
    let mut write_cut = |file: &mut fs::File| -> io::Result<()> {
        file.write_all(b"partial")?;
        Err(io::Error::other(drill::Forced))
    };
    assert!(
        doc.mutate(
            expected,
            Mutation::new(Change::Rewrite {
                source: Source::Writer(&mut write_cut),
                imported: false,
                open_only: false,
                destination: None,
            }),
        )
        .is_err()
    );
    assert!(!target.exists());
}

#[test]
fn adopt_copy_keeps_an_existing_revision_and_source_on_collision() {
    let fixture = Fixture::new("adopt-copy-exclusive");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let r1 = fixture.doc_dir().join("r1.pdf");

    // Existing regular file at r1.pdf survives a failed Source::Move.
    let copy = doc.copy_path();
    fs::write(&copy, ORIGINAL).unwrap();
    fs::write(&r1, EXTERNAL).unwrap();
    assert!(doc.adopt_copy(&copy).is_err());
    assert_eq!(fs::read(&r1).unwrap(), EXTERNAL);
    assert_eq!(fs::read(&copy).unwrap(), ORIGINAL);

    // Existing directory at r1.pdf survives a failed Source::Move.
    fs::remove_file(&r1).unwrap();
    fs::create_dir(&r1).unwrap();
    fs::write(r1.join("child"), EXTERNAL).unwrap();
    assert!(doc.adopt_copy(&copy).is_err());
    assert!(r1.is_dir());
    assert_eq!(fs::read(r1.join("child")).unwrap(), EXTERNAL);
    assert_eq!(fs::read(&copy).unwrap(), ORIGINAL);
}

#[test]
fn move_into_store_keeps_the_source_copy_when_flush_fails() {
    let fixture = Fixture::new("move-into-store-flush");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let r1 = fixture.doc_dir().join("r1.pdf");
    let copy = doc.copy_path();
    fs::write(&copy, ORIGINAL).unwrap();

    // A failed flush of r1.pdf must not delete the last whole copy.
    hooks::on("full-sync", || Err(io::Error::other(drill::Forced)));
    assert!(doc.adopt_copy(&copy).is_err());
    hooks::clear();
    assert!(!r1.exists());
    assert_eq!(fs::read(&copy).unwrap(), ORIGINAL);
}

#[test]
fn move_into_store_cleans_target_when_reopen_fails() {
    let fixture = Fixture::new("move-into-store-reopen");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let r1 = fixture.doc_dir().join("r1.pdf");
    let copy = doc.copy_path();
    fs::write(&copy, ORIGINAL).unwrap();

    // A failed reopen of r1.pdf must clean r1.pdf, keep the source copy, and let retry succeed.
    hooks::on("open-rw", || Err(io::Error::other(drill::Forced)));
    assert!(doc.adopt_copy(&copy).is_err());
    hooks::clear();
    assert!(!r1.exists());
    assert_eq!(fs::read(&copy).unwrap(), ORIGINAL);
    doc.adopt_copy(&copy).unwrap();
    assert_eq!(fs::read(&r1).unwrap(), ORIGINAL);
}

#[test]
fn move_to_copy_keeps_an_existing_entry_and_cleans_its_own() {
    let fixture = Fixture::new("move-to-copy-exclusive");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let first = append(&mut doc, EDIT_A);
    doc.retain(&[1]).unwrap();
    let second = append(&mut doc, EDIT_B);
    doc.retain(&[1, first.id, second.id]).unwrap();
    assert_eq!(
        doc.restore(Some(second.id), first.id, DraftsAfter::Clear, None)
            .unwrap(),
        RestoreResult::Committed(Some(first))
    );
    let target = fixture
        .doc_dir()
        .join(format!("r{}.pdf", doc.snapshot().next));

    // Pre-existing regular file at the copy target survives.
    fs::write(&target, EXTERNAL).unwrap();
    assert!(doc.own_current_file().is_err());
    assert_eq!(fs::read(&target).unwrap(), EXTERNAL);

    // Pre-existing directory at the copy target survives.
    fs::remove_file(&target).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("child"), EXTERNAL).unwrap();
    assert!(doc.own_current_file().is_err());
    assert!(target.is_dir());
    assert_eq!(fs::read(target.join("child")).unwrap(), EXTERNAL);

    // Failure after copy_new_working created target cleans up our copy.
    fs::remove_dir_all(&target).unwrap();
    hooks::on("copy-before-cut", || Err(io::Error::other(drill::Forced)));
    assert!(doc.own_current_file().is_err());
    hooks::clear();
    assert!(!target.exists());
}

#[test]
fn remove_on_drive_refuses_a_folder_while_remove_cleans_the_store() {
    let fixture = Fixture::new("remove-on-drive-dir");
    let folder = fixture.files.join("keep-folder");
    fs::create_dir(&folder).unwrap();
    let child = folder.join("child.txt");
    fs::write(&child, EXTERNAL).unwrap();

    let error = fsio::remove_on_drive(&folder).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::IsADirectory);
    assert!(folder.is_dir());
    assert_eq!(fs::read(&child).unwrap(), EXTERNAL);

    let file = fixture.files.join("disposable.tmp");
    fs::write(&file, EDIT_A).unwrap();
    fsio::remove_on_drive(&file).unwrap();
    assert!(!file.exists());
    fsio::remove_on_drive(&file).unwrap();

    let own = fixture.store.root().join("own-folder");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("child"), EDIT_A).unwrap();
    fsio::remove(&own).unwrap();
    assert!(!own.exists());
}

#[test]
fn failed_pre_commit_mutations_remove_own_drafts_file_and_retry_applies_once() {
    let fixture = Fixture::new("pre-commit-drafts-cleanup");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let candidate = fixture.file("ocr-candidate.pdf", &concat(&[ORIGINAL, EDIT_A, EDIT_B]));
    let mut doc = fixture.open_from(&book);

    let initial_draft = json!({"notes": [{"id": "n0", "text": "kept before retry"}]});
    assert!(matches!(
        doc.set_drafts(None, Some(initial_draft.clone()), DraftGuard::default())
            .unwrap(),
        DraftResult::Stored(_)
    ));
    assert!(doc.holds_unsaved_work());

    let dir_inventory = || -> (Vec<String>, u64) {
        let mut names = fsio::list(&fixture.doc_dir()).unwrap();
        names.sort();
        let bytes = names
            .iter()
            .map(|name| fs::metadata(fixture.doc_dir().join(name)).unwrap().len())
            .sum();
        (names, bytes)
    };
    let manifest_path = fixture.doc_dir().join("manifest.json");
    let manifest_before = fs::read(&manifest_path).unwrap();
    let (files_before, bytes_before) = dir_inventory();

    let retry_draft = json!({
        "notes": [{"id": "n1", "text": "large annotation and review draft"}],
        "review": {"page": 1, "padding": "x".repeat(4096)},
    });

    // Each attempt writes its new drafts file first, then fails during revision creation
    // (both before and after the revision file is created on disk).
    for (label, point) in [
        ("copy-new-checked", "copy-new-checked"),
        ("revision-directory-sync", "revision-directory-sync"),
    ] {
        hooks::on(point, || Err(io::Error::from(io::ErrorKind::StorageFull)));
        for attempt in 0..3 {
            let err = doc
                .mutate(
                    None,
                    Mutation {
                        change: Change::Rewrite {
                            source: Source::Path(&candidate),
                            imported: false,
                            open_only: false,
                            destination: None,
                        },
                        drafts: DraftsAfter::Replace(retry_draft.clone()),
                        inherit_text_identity: false,
                    },
                )
                .expect_err("revision copy must fail with app disk full");
            assert!(
                matches!(err, StoreError::Io(ref io) if io.kind() == io::ErrorKind::StorageFull),
                "{label} attempt {attempt}: expected StorageFull, got {err:?}"
            );
            let (files_now, bytes_now) = dir_inventory();
            assert_eq!(
                files_now, files_before,
                "{label} attempt {attempt}: failed pre-commit mutation must not leave orphan drafts or revisions"
            );
            assert_eq!(
                bytes_now, bytes_before,
                "{label} attempt {attempt}: store size must stay flat across retries"
            );
            assert_eq!(
                fs::read(&manifest_path).unwrap(),
                manifest_before,
                "{label} attempt {attempt}: manifest must remain unchanged"
            );
            assert!(
                doc.holds_unsaved_work(),
                "{label} attempt {attempt}: previous committed draft must remain proven"
            );
        }
        hooks::clear();
    }

    // Once space returns, the next attempt commits once with the new draft intact.
    let committed = doc
        .mutate(
            None,
            Mutation {
                change: Change::Rewrite {
                    source: Source::Path(&candidate),
                    imported: false,
                    open_only: false,
                    destination: None,
                },
                drafts: DraftsAfter::Replace(retry_draft.clone()),
                inherit_text_identity: false,
            },
        )
        .unwrap();
    let MutationResult::Committed(revision) = committed else {
        panic!("expected Committed after space returned, got {committed:?}");
    };
    let committed_id = revision.id;
    assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A, EDIT_B]));
    assert_eq!(doc.drafts().unwrap(), Some(retry_draft.clone()));
    assert!(doc.holds_unsaved_work());

    let reopened = fixture.reopen();
    assert_eq!(reopened.state().current.unwrap().id, committed_id);
    assert_eq!(
        current_bytes(&reopened),
        concat(&[ORIGINAL, EDIT_A, EDIT_B])
    );
    assert_eq!(reopened.drafts().unwrap(), Some(retry_draft));
    let draft_files: Vec<_> = dir_inventory()
        .0
        .into_iter()
        .filter(|name| name.starts_with("drafts-"))
        .collect();
    assert_eq!(
        draft_files.len(),
        1,
        "only the committed drafts file remains"
    );

    // A commit that already replaced the manifest before a directory-sync error keeps its drafts file.
    let after_sync_draft = json!({"notes": [{"id": "n2", "text": "must survive sync error"}]});
    let mut sync_hits = 0u32;
    hooks::on("atomic-directory-sync", move || {
        sync_hits += 1;
        // Hit 1 is write_drafts(); hit 2 is manifest.json replacement in commit_with().
        if sync_hits == 2 {
            Err(io::Error::from(io::ErrorKind::StorageFull))
        } else {
            Ok(())
        }
    });
    let sync_commit = doc
        .mutate(
            Some(committed_id),
            Mutation {
                change: Change::Rewrite {
                    source: Source::Path(&candidate),
                    imported: false,
                    open_only: false,
                    destination: None,
                },
                drafts: DraftsAfter::Replace(after_sync_draft.clone()),
                inherit_text_identity: false,
            },
        )
        .unwrap();
    hooks::clear();
    assert!(matches!(sync_commit, MutationResult::Committed(_)));
    assert_eq!(doc.drafts().unwrap(), Some(after_sync_draft.clone()));
    let reopened = fixture.reopen();
    assert_eq!(reopened.drafts().unwrap(), Some(after_sync_draft));
}

#[test]
fn an_old_file_moved_to_a_name_after_the_chooser_closed_is_noticed() {
    let dir = tempfile::tempdir().unwrap();
    let [stays, moved, target] =
        ["stays.pdf", "moved.pdf", "target.pdf"].map(|name| dir.path().join(name));
    fs::write(&stays, b"%PDF-1").unwrap();
    fs::write(&moved, b"%PDF-1").unwrap();
    let closed = std::time::SystemTime::now();
    // The clock that times files goes in steps, so the first move can still carry the time before `closed`.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        fs::rename(&moved, &target).unwrap();
        if witness::came_since(&target, closed) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "nobody was asked whether to replace it"
        );
        fs::rename(&target, &moved).unwrap();
    }
    assert!(!witness::came_since(&stays, closed));
}
